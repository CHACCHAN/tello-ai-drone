//! ONNX のモデルを読み書きする（prost。型は build.rs が proto/onnx.proto から作る）。
//!
//! 使うのは、GPU の部品（DirectML など）がモデルを載せられない時に、止まる最初のノードを探す所だけ
//! （inference.rs）。部品の誤りの文はノードの名前を言わない（2026-12-05 に実機の DirectML で YOLO-World が
//! 「MLOperatorAuthorImpl.cpp(2936) … 80070057」で止まった）ので、グラフを前から k 個のノードまでに切って載せ、
//! 載らなくなる最初の k を二分探索する。

use bytes::Bytes;
use prost::Message;

/// prost が作った ONNX の型。
#[allow(clippy::all, clippy::pedantic, dead_code, reason = "build.rs が onnx.proto から作ったコード")]
pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/onnx.rs"));
}

pub use pb::{ModelProto, NodeProto};

/// モデルを読む（重みは bytes を指したまま写さない）。
pub fn read(bytes: Bytes) -> Result<ModelProto, prost::DecodeError> {
    ModelProto::decode(bytes)
}

/// ノードの数。
pub fn node_count(model: &ModelProto) -> usize {
    model.graph.as_ref().map_or(0, |g| g.node.len())
}

/// 前から k 個のノードだけのモデル。出力は、その k 個のノードが作る値の全部
/// （型と形は書かず、ONNX Runtime に求めさせる。ここで書くと、部品と関係ない食い違いで止まりうる）。
pub fn prefix(model: &ModelProto, k: usize) -> Vec<u8> {
    let mut sub = model.clone();
    // 元のモデルの印（CoreML の変換の残しの鍵 COREML_CACHE_KEY など）を消し、切ったモデルどうしで残した物を取り違えない
    sub.metadata_props.clear();
    if let Some(graph) = sub.graph.as_mut() {
        graph.node.truncate(k);
        let outputs = graph.node.iter().flat_map(|n| &n.output).filter(|o| !o.is_empty());
        graph.output =
            outputs.map(|name| pb::ValueInfoProto { name: Some(name.clone()), ..Default::default() }).collect();
    }
    sub.encode_to_vec()
}

/// 載らなくなる最初のノードの番号（0 から）。loads(前から k 個のモデル) は、k が増えるとどこかで false になり、
/// その先もずっと false、とみなす。全体（k = ノードの数）では載らないのを確かめてから呼ぶ。
pub fn first_failing(model: &ModelProto, mut loads: impl FnMut(usize, &[u8]) -> bool) -> usize {
    let sizes: Vec<usize> = (1..=node_count(model)).collect();
    // 前から k 個で載る間は true（標準の二分探索。同じ k を 2 度聞くことがあるので、答えを覚えておく。
    // 部品に載せるのは 1 回に数秒かかる）
    let mut answers = std::collections::HashMap::new();
    sizes.partition_point(|&k| *answers.entry(k).or_insert_with(|| loads(k, &prefix(model, k))))
}

/// ノードの短い説明（種類・名前・属性）。
pub fn describe(node: &NodeProto) -> String {
    use pb::attribute_proto::AttributeType;
    let attrs: Vec<String> = node
        .attribute
        .iter()
        .map(|a| {
            let value = match a.r#type() {
                AttributeType::Int => a.i().to_string(),
                AttributeType::Float => a.f().to_string(),
                AttributeType::String => format!("\"{}\"", String::from_utf8_lossy(a.s())),
                AttributeType::Ints => format!("{:?}", a.ints),
                AttributeType::Floats => format!("{:?}", a.floats),
                other => format!("（{}）", other.as_str_name()),
            };
            format!("{}={value}", a.name())
        })
        .collect();
    let domain = if node.domain().is_empty() { "ai.onnx" } else { node.domain() };
    let attrs = if attrs.is_empty() { String::new() } else { format!("・{}", attrs.join("・")) };
    format!("{}（{domain}）\"{}\"{attrs}", node.op_type(), node.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 入力 x から Relu → Einsum → Sigmoid とつなぐ、3 つのノードのモデル。
    fn three_nodes() -> ModelProto {
        let node = |op: &str, name: &str, input: &[&str], output: &str, attribute: Vec<pb::AttributeProto>| NodeProto {
            op_type: Some(op.to_owned()),
            name: Some(name.to_owned()),
            input: input.iter().map(|s| (*s).to_owned()).collect(),
            output: vec![output.to_owned()],
            attribute,
            ..Default::default()
        };
        let equation = pb::AttributeProto {
            name: Some("equation".to_owned()),
            r#type: Some(pb::attribute_proto::AttributeType::String as i32),
            s: Some(Bytes::from_static(b"ij,jk->ik")),
            ..Default::default()
        };
        let tensor = |name: &str| pb::ValueInfoProto {
            name: Some(name.to_owned()),
            r#type: Some(pb::TypeProto {
                value: Some(pb::type_proto::Value::TensorType(pb::type_proto::Tensor {
                    elem_type: Some(pb::tensor_proto::DataType::Float as i32),
                    shape: Some(pb::TensorShapeProto {
                        dim: [2, 2]
                            .map(|n| pb::tensor_shape_proto::Dimension {
                                value: Some(pb::tensor_shape_proto::dimension::Value::DimValue(n)),
                                ..Default::default()
                            })
                            .to_vec(),
                    }),
                })),
                ..Default::default()
            }),
            ..Default::default()
        };
        ModelProto {
            ir_version: Some(10),
            opset_import: vec![pb::OperatorSetIdProto { domain: Some(String::new()), version: Some(18) }],
            graph: Some(pb::GraphProto {
                name: Some("three".to_owned()),
                node: vec![
                    node("Relu", "a", &["x"], "a_out", vec![]),
                    node("Einsum", "b", &["a_out", "a_out"], "b_out", vec![equation]),
                    node("Sigmoid", "c", &["b_out"], "y", vec![]),
                ],
                input: vec![tensor("x")],
                output: vec![tensor("y")],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn round_trips_and_cuts_the_graph() {
        let model = three_nodes();
        let back = read(Bytes::from(model.encode_to_vec())).unwrap();
        assert_eq!(back, model);
        let cut = read(Bytes::from(prefix(&model, 2))).unwrap();
        let graph = cut.graph.unwrap();
        assert_eq!(graph.node.len(), 2);
        let outputs: Vec<&str> = graph.output.iter().map(|o| o.name()).collect();
        assert_eq!(outputs, ["a_out", "b_out"]);
        assert_eq!(cut.opset_import, model.opset_import);
    }

    #[test]
    fn finds_the_first_node_that_does_not_load() {
        let model = three_nodes();
        // Einsum を含むと「載らない」とする偽の部品
        let mut tried = Vec::new();
        let index = first_failing(&model, |k, bytes| {
            tried.push(k);
            !read(Bytes::copy_from_slice(bytes)).unwrap().graph.unwrap().node.iter().any(|n| n.op_type() == "Einsum")
        });
        assert_eq!(index, 1);
        assert!(tried.len() <= 2, "{tried:?}");
        let node = &model.graph.as_ref().unwrap().node[index];
        assert_eq!(describe(node), "Einsum（ai.onnx）\"b\"・equation=\"ij,jk->ik\"");
    }

    /// 本物の ONNX Runtime（CPU）で、切ったモデルを載せて動かせ（出力の型を書かなくてよい）、載らないノード
    /// （知らない演算）を探して入力の形を添えて言える。
    ///
    /// ONNX Runtime の環境は 1 つのプロセスに 1 つだけ（cargo test は試験をスレッドで同じプロセスに
    /// 走らせる）なので、ignore にしない ONNX Runtime の試験はこの 1 つにまとめる（ignore の試験は nextest で走らせる）。
    #[test]
    #[cfg_attr(windows, ignore = "Windows は onnxruntime.dll（1.24 以上。Windows ML の物）を試験の隣に置いた時だけ")]
    fn onnx_runtime_loads_cut_graphs_and_names_the_failing_node() {
        use ort::session::Session;
        use ort::value::Tensor;

        use crate::inference::gpu;
        let env = gpu::environment(ort::init()).unwrap();

        let model = three_nodes();
        for k in 1..=3 {
            let mut session = Session::builder(&env).unwrap().commit_from_memory(&prefix(&model, k)).unwrap();
            let x = Tensor::from_array(([2usize, 2], vec![1f32, -1.0, 2.0, 0.5])).unwrap();
            let outputs = session.run(ort::inputs!["x" => x]).unwrap();
            assert_eq!(outputs.len(), k);
        }

        let mut model = three_nodes();
        let graph = model.graph.as_mut().unwrap();
        graph.node[1].op_type = Some("NoSuchOp".to_owned());
        graph.node[1].domain = Some("aidro.test".to_owned());
        model.opset_import.push(pb::OperatorSetIdProto { domain: Some("aidro.test".to_owned()), version: Some(1) });
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bad.onnx");
        std::fs::write(&path, model.encode_to_vec()).unwrap();
        let graph = gpu::Graph { name: "試し", role: "試し", file: &crate::models::DEPTH, dims: &[] };
        assert!(gpu::session(&env, &graph, &path, &gpu::plain).is_err());
        let found = gpu::failing_node(&env, &graph, &path, &gpu::plain).unwrap();
        assert!(found.starts_with("1 番目 NoSuchOp（aidro.test）\"b\"・equation=\"ij,jk->ik\""), "{found}");
        assert!(found.contains("a_out Tensor<f32>(2, 2)"), "{found}");
    }

    /// 本物の YOLO-World（.aidro/models。約 190 MB）を読み、途中（MaxSigmoidAttnBlock の Einsum の後）で切って、
    /// CPU で載せられる。書き出しの時の途中の形（「2*floor(height/32 - 1/32) + 2」などの式）が残っていてもよい。
    #[test]
    #[ignore = "本物のモデルを読む（遅い）。cargo nextest run --run-ignored all"]
    fn cuts_the_real_detector() {
        use crate::inference::gpu;
        let path = crate::models::DETECTOR.at(crate::paths::init().unwrap());
        let model = read(std::fs::read(&path).unwrap().into()).unwrap();
        assert_eq!(node_count(&model), 543);
        let env = gpu::environment(ort::init()).unwrap();
        let graph =
            gpu::Graph { name: "試し", role: "試し", file: &crate::models::DETECTOR, dims: gpu::DETECTOR.dims };
        let tmp = tempfile::tempdir().unwrap();
        let cut = tmp.path().join("cut.onnx");
        std::fs::write(&cut, prefix(&model, 336)).unwrap();
        let session = gpu::session(&env, &graph, &cut, &gpu::plain).unwrap();
        assert!(session.outputs().iter().any(|o| o.name() == "einsum"));
    }
}
