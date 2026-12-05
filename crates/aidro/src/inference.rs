//! 推論（ONNX Runtime）の用意。GPU だけで推論する（CPU の推論はしない）。
//!
//! - Windows: Windows ML（Release の zip で実行ファイルの隣に置く onnxruntime.dll・DirectML.dll・
//!   Microsoft.Windows.AI.MachineLearning.dll）。Windows 11 24H2 以降なら、Windows ML の目録から GPU の会社の部品
//!   （NVIDIA の TensorRT RTX・Intel の OpenVINO・AMD など）を Windows に用意してもらって使う。部品が無い・用意できない・
//!   載らない・動かない時と、24H2 より前の Windows 11 では、Windows ML に入っている DirectML を使う。
//! - Mac: 実行ファイルに入れた ONNX Runtime の CoreML で GPU に載せる。
//! - Linux: 開発用。推論なしで動く。gpu の載せ方は、試験（vision）が CPU の ONNX Runtime で使う。
//!
//! 起動の時に、全部のモデル（models.rs）を GPU に載せ、0 の入力で 2 回ずつ動かしてみる。1 回目で GPU 向けの
//! 変換を済ませ（飛んでいる途中で待たせない）、2 回目で速さを測ってログに出す。載らない・動かなければ止まる。

use std::path::Path;

use crate::system::Machine;

/// 推論のセッション（見つける・追う・近さ。vision）。
pub struct Inference {
    /// 使っている実行の部品（"DmlExecutionProvider"・"CoreMLExecutionProvider" など）
    pub provider: String,
    // Linux は推論なしで起動するので持たない（持つと、使わない ONNX Runtime が全部、実行ファイルにリンクされる）
    #[cfg(any(windows, target_os = "macos"))]
    pub models: gpu::Models,
}

/// GPU に載せる。Linux では起動に使わず、試験だけが CPU の ONNX Runtime で使う。
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub mod gpu {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, anyhow, bail};
    use ort::environment::Environment;
    use ort::session::Session;
    use ort::session::builder::SessionBuilder;
    use ort::value::{DynValue, Outlet, Tensor, TensorElementType, ValueType};

    use crate::models::{self, File};
    use crate::paths;

    /// YOLO-World に渡す画像の大きさ（学習の大きさ）。Tello の映像（960×720）を長い辺 640 に縮め、上下を埋める。
    pub const DETECT_SIZE: i64 = 640;
    /// YOLO-World に一度に渡す言葉の数。LLM が指す物は 1 つ。
    pub const DETECT_LABELS: i64 = 1;
    /// CLIP の文の長さ（番号の数の上限）。足りない所は終わりの印（49407）で埋める
    /// （埋めても特徴は変わらない。2026-12-05 に CPU の onnxruntime で確かめた）。
    pub const TEXT_TOKENS: i64 = 77;
    /// SAM 2.1 に箱で指す時の点の数。箱の左上と右下（ラベル 2・3）。
    pub const SAM_BOX_POINTS: i64 = 2;
    /// SAM 2.1 で追う時の点の数。指さないので、埋めの点（ラベル −1）1 つ（SAM 2 の動画の予測と同じ。
    /// 埋めの点を 2 つにすると、マスクの出し方の注意の重みが変わる）。点の数で形が変わるので、マスクのグラフを 2 つ載せる。
    pub const SAM_TRACK_POINTS: i64 = 1;

    /// GPU に載せるグラフ（ONNX のファイル 1 つ）。
    pub struct Graph {
        /// ログに出す名前
        pub name: &'static str,
        /// 何をするグラフか（起動のログに出す）
        pub role: &'static str,
        pub file: &'static File,
        /// 形の決まっていない次元を決めておく（GPU の部品の変換が 1 回で済み、速くなる）
        pub dims: &'static [(&'static str, i64)],
    }

    impl Graph {
        #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code, reason = "使うのは Mac の CoreML だけ"))]
        /// 部品が変換した物を残すフォルダーの名前（グラフごと）。CoreML は変換した物をモデルのファイルで見分け、
        /// 次元の上書きを見ないので、同じファイルから形を変えて作る 2 つのグラフ（SAM 2.1 の箱で指す・マスク）が
        /// 1 つの変換物を取り合い、形が合わずに動かなかった（2026-12-05 の Mac の実機）。ファイルと次元で分ける。
        /// モデルを替えた時に古い変換物を使わないよう、SHA-256 の頭も入れる。
        pub fn cache_name(&self) -> String {
            let mut name = format!("{}-{}", self.file.path.replace(['/', '.'], "_"), &self.file.sha256[..12]);
            for (dim, size) in self.dims {
                name.push_str(&format!("-{dim}{size}"));
            }
            name
        }
    }

    pub const DETECTOR: Graph = Graph {
        name: "見つける（YOLO-World v2-L）",
        role: "言葉で指した物を、映像の中から探して箱で囲む",
        file: &models::DETECTOR,
        dims: &[("batch", 1), ("height", DETECT_SIZE), ("width", DETECT_SIZE), ("num_classes", DETECT_LABELS)],
    };
    const TEXT_ENCODER: Graph = Graph {
        name: "言葉の特徴（CLIP）",
        role: "探す物の言葉（「赤いボール」など）を、見つけるモデルが読める数にする",
        file: &models::TEXT_ENCODER,
        dims: &[("batch_size", 1), ("sequence_length", TEXT_TOKENS)],
    };
    const SAM_VISION: Graph = Graph {
        name: "追う・画像（SAM 2.1）",
        role: "映像の 1 枚を読み、どこに何があるかの特徴にまとめる",
        file: &models::TRACKER.vision_encoder,
        dims: &[],
    };
    const SAM_PROMPT: Graph = Graph {
        name: "追う・箱で指す（SAM 2.1）",
        role: "追い始めの 1 枚で、見つけた箱の中の物の形を切り抜く",
        file: &models::TRACKER.mask_decoder,
        dims: &[("num_points", SAM_BOX_POINTS)],
    };
    const SAM_DECODER: Graph = Graph {
        name: "追う・マスク（SAM 2.1）",
        role: "2 枚目から、覚えている物を今の 1 枚で探し、形を出す",
        file: &models::TRACKER.mask_decoder,
        dims: &[("num_points", SAM_TRACK_POINTS)],
    };
    const SAM_MEMORY: Graph = Graph {
        name: "追う・覚える（SAM 2.1）",
        role: "見つけた物の見た目と位置を、次の 1 枚のために覚える",
        file: &models::TRACKER.memory_encoder,
        dims: &[],
    };
    const SAM_ATTENTION: Graph = Graph {
        name: "追う・思い出す（SAM 2.1）",
        role: "覚えている物を、今の 1 枚と照らし合わせる",
        file: &models::TRACKER.memory_attention,
        dims: &[],
    };
    const SAM_POINTER: Graph = Graph {
        name: "追う・時の埋め込み（SAM 2.1）",
        role: "覚えた物が何枚前の物かを数にする",
        file: &models::TRACKER.pointer_tpos,
        dims: &[],
    };
    const DEPTH: Graph = Graph {
        name: "近さ（Depth Anything V2 Small）",
        role: "映像の 1 枚から、物までの近さの見当をつける",
        file: &models::DEPTH,
        dims: &[],
    };

    /// 載せる順（Models を作る順と同じ）。
    const ALL: [&Graph; 9] = [
        &DETECTOR,
        &TEXT_ENCODER,
        &SAM_VISION,
        &SAM_PROMPT,
        &SAM_DECODER,
        &SAM_MEMORY,
        &SAM_ATTENTION,
        &SAM_POINTER,
        &DEPTH,
    ];

    /// GPU に載せたモデル。
    pub struct Models {
        pub detector: Session,
        pub text_encoder: Session,
        pub tracker: Tracker,
        pub depth: Session,
    }

    /// SAM 2.1 の 5 つのグラフ（マスクのグラフは、点の数を変えて 2 つ載せる）。
    pub struct Tracker {
        pub vision_encoder: Session,
        /// 箱で指す（最初のフレーム。点 2 つ）
        pub prompt_decoder: Session,
        /// 追う（次のフレームから。埋めの点 1 つ）
        pub mask_decoder: Session,
        pub memory_encoder: Session,
        pub memory_attention: Session,
        pub pointer_tpos: Session,
    }

    /// 全部のグラフを、one で載せて動かしてみる。1 つでも駄目なら Err。
    #[cfg_attr(
        target_os = "macos",
        allow(dead_code, reason = "Mac は load_explained だけを使う（Windows の部品と試験が使う）")
    )]
    pub fn load(base: &Path, one: impl FnMut(&Graph, &Path) -> Result<Session>) -> Result<Models> {
        load_with(base, one, |_, _| {})
    }

    /// load と同じ。載らない・動かないグラフがあれば、Err を返す前に explain を呼ぶ（待つ間のログを止めてから）。
    fn load_with(
        base: &Path,
        mut one: impl FnMut(&Graph, &Path) -> Result<Session>,
        mut explain: impl FnMut(&Graph, &Path),
    ) -> Result<Models> {
        let start = Instant::now();
        tracing::info!("モデルを GPU に載せ、試しに動かします（{} 個。1 つずつ）", ALL.len());
        let mut sessions = Vec::with_capacity(ALL.len());
        for (i, graph) in ALL.iter().enumerate() {
            let step = format!("[{}/{}] {}", i + 1, ALL.len(), graph.name);
            tracing::info!("{step}: {}", graph.role);
            let path = graph.file.at(base);
            let session = telling_while_waiting(&step, || {
                let start = Instant::now();
                let mut session = one(graph, &path)?;
                let loading = start.elapsed();
                warm_up(&mut session, graph)
                    .map(|took| {
                        tracing::info!(
                            "{step}: 載った（載せる {:.1} 秒・試し 1 回目 {} ms・2 回目 {} ms）",
                            loading.as_secs_f64(),
                            took[0].as_millis(),
                            took[1].as_millis()
                        );
                    })
                    .with_context(|| format!("{} を GPU で動かせません", paths::show(&path)))?;
                Ok::<_, anyhow::Error>(session)
            })
            .inspect_err(|_| explain(graph, &path))?;
            sessions.push(session);
        }
        tracing::info!("モデルを全部載せました（{:.0} 秒）", start.elapsed().as_secs_f64());
        let Ok(
            [
                detector,
                text_encoder,
                vision_encoder,
                prompt_decoder,
                mask_decoder,
                memory_encoder,
                memory_attention,
                pointer_tpos,
                depth,
            ],
        ) = <[Session; 9]>::try_from(sessions)
        else {
            unreachable!("ALL の数と合う");
        };
        let tracker =
            Tracker { vision_encoder, prompt_decoder, mask_decoder, memory_encoder, memory_attention, pointer_tpos };
        Ok(Models { detector, text_encoder, tracker, depth })
    }

    /// SessionBuilder に実行の部品を足して返す（載らない時に、止まるノードを探すため、何度でも呼べる）。
    /// グラフは、載せるグラフそのものの時だけ Some。止まるノードを探す時（前から切った物を載せる）は None で、
    /// 部品が変換した物を残さない（切った物の変換物が、本物のグラフのフォルダーに混ざる）。
    pub trait How: Fn(SessionBuilder, Option<&Graph>) -> Result<SessionBuilder, ort::Error<SessionBuilder>> {}
    impl<F: Fn(SessionBuilder, Option<&Graph>) -> Result<SessionBuilder, ort::Error<SessionBuilder>>> How for F {}

    /// 部品を足さない（CPU で動かす。止まるノードを探す時の形の確かめと、試験）。
    #[allow(clippy::result_large_err, reason = "ort の SessionBuilder の誤りの型が大きい（How の形に合わせる）")]
    pub fn plain(builder: SessionBuilder, _: Option<&Graph>) -> Result<SessionBuilder, ort::Error<SessionBuilder>> {
        Ok(builder)
    }

    /// 部品と、このアプリの決まり（メモリの先読みなし・順に動かす・次元の上書き）を付けた SessionBuilder。
    fn builder(env: &Environment, graph: &Graph, how: &impl How, whole: bool) -> Result<SessionBuilder, ort::Error> {
        let mut builder = how(Session::builder(env)?, whole.then_some(graph))?
            // DirectML は、メモリの使い方の先読みと、並列の実行に対応しない（ほかの部品でも害は無い）
            .with_memory_pattern(false)?
            .with_parallel_execution(false)?;
        for (name, size) in graph.dims {
            builder = builder.with_dimension_override(*name, *size)?;
        }
        Ok(builder)
    }

    /// モデルを 1 つ載せる。
    pub fn session(env: &Environment, graph: &Graph, path: &Path, how: &impl How) -> Result<Session> {
        let shown = paths::show(path);
        let session = builder(env, graph, how, true)
            .and_then(|mut b| b.commit_from_file(path))
            .map_err(|e| anyhow!("{shown} を GPU に載せられません: {e}"))?;
        let inputs: Vec<String> = session.inputs().iter().map(|o| format!("{} {}", o.name(), o.dtype())).collect();
        tracing::debug!("{shown}: 入力 {}", inputs.join(" / "));
        Ok(session)
    }

    /// 全部のグラフを載せる。載らないグラフがあれば、止まる最初のノードを探してログに出してから Err
    /// （部品の誤りの文はノードの名前を言わない）。
    pub fn load_explained(env: &Environment, base: &Path, how: impl How) -> Result<Models> {
        load_with(
            base,
            |graph, path| session(env, graph, path, &how),
            |graph, path| match failing_node(env, graph, path, &how) {
                Ok(found) => tracing::error!("{}: 載らない・動かない最初のノード: {found}", graph.name),
                Err(e) => tracing::warn!("{}: 載らない・動かないノードを探せません: {e:#}", graph.name),
            },
        )
    }

    /// 載らないモデルを、前から k 個のノードに切って載せ、載らなくなる最初のノードを探す（onnx.rs）。
    /// 見つけたノードまでを CPU で 0 の入力で動かし、入力と出力の本当の形も添える。
    pub fn failing_node(env: &Environment, graph: &Graph, path: &Path, how: &impl How) -> Result<String> {
        let model = crate::onnx::read(std::fs::read(path)?.into())?;
        let count = crate::onnx::node_count(&model);
        tracing::info!(
            "{}: 載らないノードを探します（ノード {count} 個を前から切って、{} 回ほど載せてみます）",
            graph.name,
            usize::BITS - count.leading_zeros()
        );
        // 載せるだけでなく 1 回動かす（載っても、1 回目に動かせない部品がある）
        let index = crate::onnx::first_failing(&model, |k, bytes| {
            let works = builder(env, graph, how, false)
                .and_then(|mut b| b.commit_from_memory(bytes))
                .map_err(anyhow::Error::from)
                .and_then(|mut s| run_zeros(&mut s, graph))
                .is_ok();
            tracing::info!("  前から {k} 個のノード: {}", if works { "動く" } else { "載らない・動かない" });
            works
        });
        let graph_proto = model.graph.as_ref().context("グラフがありません")?;
        let Some(node) = graph_proto.node.get(index) else {
            bail!("切ると全部載って動きました（どのノードかは決められません）");
        };
        if index == 0 {
            // 二分探索は「前から 1 個なら動く」とみなすので、ここはノードではなく、部品・GPU の側の訳かもしれない
            bail!(
                "最初のノード（{}）だけでも載らない・動かないので、ノードではなく、部品か GPU の側の訳かもしれません",
                crate::onnx::describe(node)
            );
        }
        // そのノードまで（CPU でも動かないノードなら、その手前まで。入力の形だけ分かる）
        let shapes = shapes_on_cpu(env, graph, &crate::onnx::prefix(&model, index + 1))
            .or_else(|_| shapes_on_cpu(env, graph, &crate::onnx::prefix(&model, index)))
            .unwrap_or_else(|e| {
                tracing::debug!("形を求められません: {e:#}");
                Default::default()
            });
        let shape = |name: &String| {
            let constant =
                graph_proto.initializer.iter().find(|t| t.name() == name).map(|t| format!("定数 {:?}", t.dims));
            let shown = constant.or_else(|| shapes.get(name).cloned()).unwrap_or_else(|| "?".to_owned());
            format!("{name} {shown}")
        };
        let inputs: Vec<String> = node.input.iter().map(shape).collect();
        let outputs: Vec<String> = node.output.iter().map(shape).collect();
        Ok(format!(
            "{index} 番目 {}・入力 {}・出力 {}",
            crate::onnx::describe(node),
            inputs.join("・"),
            outputs.join("・")
        ))
    }

    /// 切ったモデルを CPU で 0 の入力で動かし、値の名前と形（入力と、全部の出力）。
    fn shapes_on_cpu(
        env: &Environment,
        graph: &Graph,
        bytes: &[u8],
    ) -> Result<std::collections::HashMap<String, String>> {
        let mut session = builder(env, graph, &plain, false).and_then(|mut b| b.commit_from_memory(bytes))?;
        let inputs = session.inputs().iter().map(|input| zeros(input, graph)).collect::<Result<Vec<_>>>()?;
        let mut shapes: std::collections::HashMap<String, String> =
            inputs.iter().map(|(name, value)| (name.clone(), value.dtype().to_string())).collect();
        let outputs = session.run(inputs.iter().map(|(name, value)| (name.as_str(), value)).collect::<Vec<_>>())?;
        shapes.extend(outputs.iter().map(|(name, value)| (name.to_owned(), value.dtype().to_string())));
        Ok(shapes)
    }

    /// 載せるのに長くかかる間、これだけ経つごとに「まだ載せています」とログに出す。部品によっては、初回の
    /// GPU 向けの変換に数分かかり、その間ログが止まるので、固まったのか待てばよいのかが分からない
    /// （2026-12-05 に実機の AMD の部品で YOLO-World を載せた時、部品の警告の後でログが止まった）。
    const STILL_LOADING: Duration = Duration::from_secs(30);

    /// work（グラフ 1 つを載せて動かす）の間、長くかかれば STILL_LOADING ごとにログに出す。
    fn telling_while_waiting<T>(step: &str, work: impl FnOnce() -> T) -> T {
        let (done, waiting) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let start = Instant::now();
                while waiting.recv_timeout(STILL_LOADING) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    tracing::info!(
                        "{step}: GPU 向けに変換しています（{} 秒。変換した物が残っていない初回だけ長い）",
                        start.elapsed().as_secs()
                    );
                }
            });
            let result = work();
            drop(done);
            result
        })
    }

    /// 0 の入力で 2 回動かし、かかった時間（1 回目は GPU 向けの変換を含む・2 回目が本番の速さ）。
    fn warm_up(session: &mut Session, graph: &Graph) -> Result<[Duration; 2]> {
        let inputs = session.inputs().iter().map(|input| zeros(input, graph)).collect::<Result<Vec<_>>>()?;
        let mut took = [Duration::ZERO; 2];
        for t in &mut took {
            let start = Instant::now();
            session.run(inputs.iter().map(|(name, value)| (name.as_str(), value)).collect::<Vec<_>>())?;
            *t = start.elapsed();
        }
        Ok(took)
    }

    /// 0 の入力で 1 回動かす（載らないノードを探す時）。
    fn run_zeros(session: &mut Session, graph: &Graph) -> Result<()> {
        let inputs = session.inputs().iter().map(|input| zeros(input, graph)).collect::<Result<Vec<_>>>()?;
        session.run(inputs.iter().map(|(name, value)| (name.as_str(), value)).collect::<Vec<_>>())?;
        Ok(())
    }

    /// 入力 1 つ分の 0 のテンソル。形の決まっていない次元は graph.dims で決める。
    fn zeros(input: &Outlet, graph: &Graph) -> Result<(String, DynValue)> {
        let ValueType::Tensor { ty, shape, dimension_symbols } = input.dtype() else {
            bail!("{} の入力 {} がテンソルではありません", graph.name, input.name());
        };
        let shape = shape
            .iter()
            .zip(dimension_symbols.iter())
            .map(|(&size, symbol)| {
                if size >= 0 {
                    return Ok(size);
                }
                graph.dims.iter().find(|(name, _)| name == symbol).map(|(_, size)| *size).ok_or_else(|| {
                    anyhow!("{} の入力 {} の次元 {symbol} の大きさが決まっていません", graph.name, input.name())
                })
            })
            .collect::<Result<Vec<i64>>>()?;
        let count = shape.iter().product::<i64>() as usize;
        let value = match ty {
            TensorElementType::Float32 => Tensor::from_array((shape, vec![0f32; count]))?.into_dyn(),
            TensorElementType::Int64 => Tensor::from_array((shape, vec![0i64; count]))?.into_dyn(),
            TensorElementType::Int32 => Tensor::from_array((shape, vec![0i32; count]))?.into_dyn(),
            other => bail!("{} の入力 {} の型 {other:?} には対応していません", graph.name, input.name()),
        };
        Ok((input.name().to_owned(), value))
    }

    pub fn environment(builder: ort::environment::EnvironmentBuilder) -> Result<Environment> {
        builder
            .with_name("aidro")
            .with_telemetry(false)
            .build()
            .map_err(|e| anyhow!("{e}"))
            .context("ONNX Runtime を始められません")
    }

    /// この環境で使える実行の部品と、その機器（表示用）。
    pub fn devices(env: &Environment) -> Vec<String> {
        env.devices().map(|d| format!("{}（{:?}）", d.ep().unwrap_or("?"), d.hardware_device().ty())).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn telling_while_waiting_returns_at_once_when_the_work_ends() {
            let start = Instant::now();
            assert_eq!(telling_while_waiting("[9/9] 試し", || 7), 7);
            assert!(start.elapsed() < STILL_LOADING);
        }

        #[test]
        fn every_graph_has_its_own_cache_folder() {
            let names: std::collections::HashSet<String> = ALL.iter().map(|g| g.cache_name()).collect();
            assert_eq!(names.len(), ALL.len(), "{names:?}");
            assert_eq!(SAM_DECODER.cache_name(), "sam2_1-hiera-small_mask_decoder_onnx-999b3b47bf2e-num_points1");
        }
    }
}

#[cfg(windows)]
mod windows_ml {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result, anyhow, bail};
    use ort::AsPointer;
    use ort::environment::Environment;
    use ort::memory::DeviceType;

    use crate::system::Gpu;
    use crate::winml;

    /// Release の zip で実行ファイルの隣に置く Windows ML の DLL。
    pub const DLLS: [&str; 3] = ["onnxruntime.dll", "DirectML.dll", "Microsoft.Windows.AI.MachineLearning.dll"];

    /// Windows ML の DLL がある所（実行ファイルの隣）。無ければ、足りない物を言う。
    pub fn dir() -> Result<PathBuf> {
        let exe = std::env::current_exe().context("実行ファイルの場所が分かりません")?;
        let dir =
            exe.parent().map(Path::to_path_buf).ok_or_else(|| anyhow!("実行ファイルのフォルダーが分かりません"))?;
        let missing: Vec<&str> = DLLS.iter().copied().filter(|name| !dir.join(name).is_file()).collect();
        if !missing.is_empty() {
            bail!(
                "推論の実行環境（{}）が実行ファイルの隣にありません。Release の zip を展開した物を、フォルダーごと使ってください（開発では cargo xtask winml で置けます）",
                missing.join("・")
            );
        }
        Ok(dir)
    }

    pub fn environment(dir: &Path) -> Result<Environment> {
        let dll = dir.join(DLLS[0]);
        let builder = ort::init_from(&dll).map_err(|e| anyhow!("{} を読み込めません（{e}）", dll.display()))?;
        super::gpu::environment(builder)
    }

    /// 機器が、使う GPU（会社の番号と機器の番号。どちらも DXGI と同じ PCI の番号）か。
    fn is_gpu(device: &ort::device::Device<'_>, gpu: &Gpu) -> bool {
        let hardware = device.hardware_device();
        // SAFETY: hardware は env が持つ有効な機器
        let vendor = unsafe { (ort::api().HardwareDevice_VendorId)(hardware.ptr()) };
        hardware.ty() == DeviceType::GPU && vendor == gpu.vendor_id && hardware.id() == gpu.device_id
    }

    /// 使う GPU の機器を持つ、登録した部品の名前。
    pub fn find_gpu_ep(env: &Environment, eps: &HashSet<String>, gpu: &Gpu) -> Option<String> {
        env.devices()
            .filter(|d| is_gpu(d, gpu))
            .filter_map(|d| d.ep().ok().map(str::to_owned))
            .find(|ep| eps.contains(ep))
    }

    /// その部品の、使う GPU の機器 1 つ。部品には機器を 1 つだけ渡す（AMD の部品は、内蔵と外付けの GPU を
    /// 2 つ渡すと「only supports selection for a single device」で載せられない。2026-12-05 に実機で起きた）。
    pub fn gpu_device<'e>(env: &'e Environment, ep: &str, gpu: &Gpu) -> Option<ort::device::Device<'e>> {
        env.devices().find(|d| d.ep().is_ok_and(|name| name == ep) && is_gpu(d, gpu))
    }

    /// 部品が GPU 向けに変換した物を models/ に残し、2 回目からの起動を速くする部品の設定（ort の with_devices の
    /// 形。「部品の名前.設定の名前」）。残し方の分かっていない部品は空。
    ///
    /// AMD の部品（中は MIGraphX）は、置き場を渡さないと起動のたびに変換し直す（2026-12-05 の実機で、YOLO-World
    /// だけで約 5 分）。設定の名前は onnxruntime-ep-amdgpu の examples/mxr_cache（Windows ML の AMD の部品）による。
    /// 変換した物は MIGraphX の版・GPU・入力の形ごとに分かれ、部品や driver が新しくなれば変換し直す。
    pub fn cache_options(ep: &str, base: &Path) -> Vec<(String, String)> {
        let (key, folder) = match ep {
            "AMDGPUExecutionProvider" => ("cache_dir", "amdgpu-cache"),
            _ => return Vec::new(),
        };
        let dir = base.join(crate::models::DIR).join(folder);
        // 部品が置き場を作るかは書かれていないので、作っておく
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("{} を作れません（変換した物を残さず、起動のたびに変換します）: {e}", dir.display());
            return Vec::new();
        }
        vec![(format!("{ep}.{key}"), dir.display().to_string())]
    }

    /// Windows ML の目録を開く。
    pub fn catalog(dir: &Path) -> Result<winml::Catalog> {
        // 目録は内部で WinRT を使うので、このスレッドで COM を始めておく（始めてあれば何もしない）
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        winml::Catalog::open(&dir.join(DLLS[2]))
    }

    /// 目録にある部品（表示用）。
    pub fn describe(providers: &[winml::Provider]) -> String {
        if providers.is_empty() {
            return "なし".to_owned();
        }
        let list: Vec<String> = providers
            .iter()
            .map(|p| {
                let note = if p.certified { "" } else { "・認証なし" };
                format!("{} {}（{:?}{note}）", p.name, p.version, p.ready)
            })
            .collect();
        list.join("、")
    }

    /// 目録から GPU の会社の部品を用意して登録し、この GPU で使える部品の名前を返す。
    pub fn vendor_ep(env: &Environment, dir: &Path, gpu: &Gpu) -> Result<Option<String>> {
        let catalog = catalog(dir)?;
        let providers = catalog.providers()?;
        tracing::info!("Windows ML の目録にある部品: {}", describe(&providers));
        if providers.is_empty() {
            return Ok(None);
        }
        let before: HashSet<String> = env.devices().filter_map(|d| d.ep().ok().map(str::to_owned)).collect();
        for provider in providers.iter().filter(|p| p.certified) {
            if provider.ready != winml::ReadyState::Ready {
                tracing::info!(
                    "{} を Windows に用意してもらいます（初回はダウンロードに時間がかかります）",
                    provider.name
                );
            }
            match catalog.ensure_ready(&provider.name) {
                Ok(library) => {
                    if let Err(e) = env.register_ep_library(&provider.name, &library) {
                        tracing::warn!("{} を登録できません: {e}", provider.name);
                    }
                }
                Err(e) => tracing::warn!("{} を用意できません: {e:#}", provider.name),
            }
        }
        let added: HashSet<String> =
            env.devices().filter_map(|d| d.ep().ok().map(str::to_owned)).filter(|ep| !before.contains(ep)).collect();
        Ok(find_gpu_ep(env, &added, gpu))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keeps_what_the_amd_provider_compiled_in_models() {
            let base = tempfile::tempdir().unwrap();
            let options = cache_options("AMDGPUExecutionProvider", base.path());
            assert_eq!(options.len(), 1);
            assert_eq!(options[0].0, "AMDGPUExecutionProvider.cache_dir");
            assert!(Path::new(&options[0].1).is_dir());
            assert!(cache_options("OpenVINOExecutionProvider", base.path()).is_empty());
        }
    }
}

/// 推論を用意する。Linux では None（推論なし）。
#[cfg(windows)]
#[allow(clippy::result_large_err)] // ort の SessionBuilder の誤りの型が大きい
pub fn init(base: &Path, machine: &Machine) -> anyhow::Result<Option<Inference>> {
    let dir = windows_ml::dir()?;
    let env = windows_ml::environment(&dir)?;
    // Windows では、使える GPU が無ければ system::check で止まっている
    let chosen_gpu = machine.gpu.as_ref().ok_or_else(|| anyhow::anyhow!("使う GPU が決まっていません"))?;

    let chosen = if machine.os_build >= crate::system::VENDOR_EP_BUILD {
        windows_ml::vendor_ep(&env, &dir, chosen_gpu).unwrap_or_else(|e| {
            tracing::warn!("GPU の会社の部品を用意できません（{e:#}）。DirectML を使います");
            None
        })
    } else {
        tracing::info!("Windows 11 24H2 より前なので、GPU の会社の部品は使わず、DirectML を使います");
        None
    };
    if let Some(ep) = &chosen {
        tracing::info!("推論には GPU の会社の部品 {ep} を使います");
        let options = windows_ml::cache_options(ep, base);
        // 部品は、使う GPU の機器を持つ物だけを選んでいる（find_gpu_ep）ので、機器は見つかる
        let loaded = gpu::load(base, |graph, path| {
            gpu::session(&env, graph, path, &|b, _| {
                b.with_devices(windows_ml::gpu_device(&env, ep, chosen_gpu), Some(&options))
            })
        });
        match loaded {
            Ok(models) => return Ok(Some(Inference { provider: ep.clone(), models })),
            Err(e) => tracing::warn!("{ep} では載せられない・動かないので、DirectML を使います: {e:#}"),
        }
    }
    tracing::info!("推論には DirectML を使います");
    // 載らなければ、止まる最初のノードをログに出す（直す時の手がかり）
    let models = gpu::load_explained(&env, base, |b, _| {
        // 番号は DXGI の EnumAdapters1 の順（system が使う GPU に合わせて調べた物）
        b.with_execution_providers([ort::ep::DirectML::default()
            .with_device_id(chosen_gpu.dml_index as i32)
            .build()
            .error_on_failure()])
    })?;
    Ok(Some(Inference { provider: "DmlExecutionProvider".to_owned(), models }))
}

/// 推論を用意する。Linux では None（推論なし）。
#[cfg(target_os = "macos")]
#[allow(clippy::result_large_err)] // ort の SessionBuilder の誤りの型が大きい
pub fn init(base: &Path, _machine: &Machine) -> anyhow::Result<Option<Inference>> {
    use ort::ep::coreml::{ComputeUnits, ModelFormat};

    let env = gpu::environment(ort::init())?;
    tracing::info!("推論には CoreML を使います");
    // CoreML が変換したモデルを残し、2 回目からの起動を速くする
    // （フォルダーを作れない・止まるノードを探す時は、残さずに毎回変換する）
    let cache = base.join(crate::models::DIR).join("coreml-cache");
    let models = gpu::load_explained(&env, base, |b, graph| {
        let ep = ort::ep::CoreML::default()
            .with_model_format(ModelFormat::MLProgram)
            .with_compute_units(ComputeUnits::CPUAndGPU);
        let dir = graph.map(|g| cache.join(g.cache_name()));
        let ep = match dir.map(|d| std::fs::create_dir_all(&d).map(|()| d)) {
            Some(Ok(dir)) => ep.with_model_cache_dir(dir.display()),
            Some(Err(e)) => {
                tracing::warn!("変換したモデルを残すフォルダーを作れません（毎回変換します）: {e}");
                ep
            }
            None => ep,
        };
        b.with_execution_providers([ep.build().error_on_failure()])
    })?;
    Ok(Some(Inference { provider: "CoreMLExecutionProvider".to_owned(), models }))
}

/// 推論を用意する。Linux では None（推論なし）。
#[cfg(not(any(windows, target_os = "macos")))]
pub fn init(_base: &Path, _machine: &Machine) -> anyhow::Result<Option<Inference>> {
    Ok(None)
}

/// 推論の実行環境を読み込めるかだけを確かめる（--check。モデルは載せない）。使える部品の一覧を返す。
#[cfg(windows)]
pub fn probe() -> anyhow::Result<Vec<String>> {
    let dir = windows_ml::dir()?;
    let env = windows_ml::environment(&dir)?;
    // 目録は見るだけ（部品のダウンロードはしない）。使えるのは Windows 11 24H2 以降
    match windows_ml::catalog(&dir).and_then(|c| c.providers()) {
        Ok(providers) => tracing::info!("Windows ML の目録にある部品: {}", windows_ml::describe(&providers)),
        Err(e) => tracing::warn!("Windows ML の目録を開けません（{e:#}）。起動の時は DirectML を使います"),
    }
    Ok(gpu::devices(&env))
}

/// 推論の実行環境を読み込めるかだけを確かめる（--check。モデルは載せない）。使える部品の一覧を返す。
#[cfg(target_os = "macos")]
pub fn probe() -> anyhow::Result<Vec<String>> {
    let env = gpu::environment(ort::init())?;
    Ok(gpu::devices(&env))
}

/// 推論の実行環境を読み込めるかだけを確かめる（--check。モデルは載せない）。使える部品の一覧を返す。
#[cfg(not(any(windows, target_os = "macos")))]
pub fn probe() -> anyhow::Result<Vec<String>> {
    Ok(Vec::new())
}
