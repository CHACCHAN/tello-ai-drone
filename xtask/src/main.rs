//! AI.dro の開発の道具。`cargo xtask <仕事>` で動かす（.cargo/config.toml の alias）。
//!
//! - `winml`: Windows ML の DLL（ONNX Runtime・DirectML・Windows ML）を、開発で作った aidro.exe の隣に置く。
//! - `dist`: 配る zip（実行ファイル・推論の実行環境・説明・ライセンス）を target/dist/ に作る。
//! - `brand`: ロゴの SVG と、画面の上の帯のロゴを、1 つの形の定義（brand.rs）から書き出す。
//!
//! 外から取る物（NuGet のパッケージ）は、版と SHA-256 をここに固定し、合わなければ使わない。

mod brand;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

const HELP: &str = "\
cargo xtask <仕事>

  winml [--into <フォルダー>]
      Windows ML の DLL（onnxruntime.dll・DirectML.dll・Microsoft.Windows.AI.MachineLearning.dll）を置く。
      既定の置き場: Windows では target/debug、ほかでは target/x86_64-pc-windows-msvc/debug（cargo xwin build の出力）
  dist [--target <triple>]
      リリースの版を作り、配る zip と、その SHA-256 を target/dist/ に書く。
      target: x86_64-pc-windows-msvc（Windows。Windows 以外では cargo xwin で作る）か aarch64-apple-darwin（Mac。Mac でだけ作れる）。
      既定はこの PC の target
  check-dist [--target <triple>]
      dist で作った zip を target/xtask/check-dist/ に展開し、aidro --version と aidro --check を動かす。
      --check は 0（この PC で動く）か 4（GPU が無い・足りない）で終わり、推論の実行環境を読み込めていれば通る（CI の確かめ）
  brand
      ロゴ（crates/aidro/ui/static/brand/ の SVG と、index.html の .brand-logo）を、xtask/src/brand.rs の形から書き出す
  help
      これを出す";

/// NuGet のパッケージ（zip）。
struct Nupkg {
    id: &'static str,
    version: &'static str,
    sha256: &'static str,
}

impl Nupkg {
    fn url(&self) -> String {
        format!("https://api.nuget.org/v3-flatcontainer/{0}/{1}/{0}.{1}.nupkg", self.id, self.version)
    }
}

/// Windows ML（ONNX Runtime 1.30・DirectML・EP の目録）。配る時は、同梱の license.txt に従う。
const WINML: Nupkg = Nupkg {
    id: "microsoft.windows.ai.machinelearning",
    version: "2.6.93",
    sha256: "219bd7862a617f63f95e598c1c7e3b7c21c1e0fa28bf54ff9e6484d72ff6eba6",
};
/// Mac の ONNX Runtime（ort クレートが静的にリンクする 1.31）のライセンスの文書を取るためだけに使う。
const ORT_NOTICES: Nupkg = Nupkg {
    id: "microsoft.ml.onnxruntime.managed",
    version: "1.31.0",
    sha256: "c632dc49e68cab65407b75f9680fa22a648eafabba9a71be697ede71599be626",
};

const WINML_NATIVE: &str = "runtimes/win-x64/native";
const WINML_DLLS: [&str; 3] = ["onnxruntime.dll", "DirectML.dll", "Microsoft.Windows.AI.MachineLearning.dll"];

const WINDOWS: &str = "x86_64-pc-windows-msvc";
const MAC: &str = "aarch64-apple-darwin";

fn main() {
    if let Err(e) = run() {
        eprintln!("エラー: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| -> Result<Option<String>> {
        match args.iter().position(|a| a == name) {
            None => Ok(None),
            Some(i) => args.get(i + 1).cloned().map(Some).with_context(|| format!("{name} の後に値がありません")),
        }
    };
    match args.first().map(String::as_str) {
        Some("winml") => {
            let into = flag("--into")?.map(PathBuf::from);
            winml(into)
        }
        Some("dist") => {
            let target = flag("--target")?;
            dist(target)
        }
        Some("brand") => brand::run(&root()),
        Some("check-dist") => {
            let target = flag("--target")?;
            check_dist(target)
        }
        None | Some("help" | "--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some(other) => bail!("知らない仕事です: {other}\n\n{HELP}"),
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask/ の親がリポジトリ").to_owned()
}

fn cargo() -> Command {
    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(root());
    command
}

fn output(mut command: Command) -> Result<String> {
    let out = command.output().with_context(|| format!("{command:?} を動かせません"))?;
    if !out.status.success() {
        bail!("{command:?} が失敗しました:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn status(mut command: Command) -> Result<()> {
    eprintln!("> {command:?}");
    let status = command.status().with_context(|| format!("{command:?} を動かせません"))?;
    if !status.success() {
        bail!("{command:?} が失敗しました（{status}）");
    }
    Ok(())
}

fn host() -> Result<String> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let mut command = Command::new(rustc);
    command.arg("-vV");
    let text = output(command)?;
    text.lines().find_map(|l| l.strip_prefix("host: ")).map(str::to_owned).context("rustc -vV に host がありません")
}

fn metadata(target: Option<&str>) -> Result<Value> {
    let mut command = cargo();
    command.args(["metadata", "--format-version", "1", "--locked"]);
    if let Some(target) = target {
        command.args(["--filter-platform", target]);
    }
    Ok(serde_json::from_str(&output(command)?)?)
}

fn target_dir(meta: &Value) -> Result<PathBuf> {
    meta["target_directory"].as_str().map(PathBuf::from).context("cargo metadata に target_directory がありません")
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// パッケージを target/xtask/ に取る（有れば、SHA-256 を確かめて使い回す）。
fn fetch(pkg: &Nupkg, cache: &Path) -> Result<Vec<u8>> {
    let path = cache.join(format!("{}.{}.nupkg", pkg.id, pkg.version));
    if let Ok(bytes) = fs::read(&path) {
        if sha256_hex(&bytes) == pkg.sha256 {
            return Ok(bytes);
        }
        eprintln!("{} の中身が違うので、取り直します", path.display());
    }
    let url = pkg.url();
    eprintln!("取ります: {url}");
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("aidro-xtask/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(600))
        .build()?;
    let bytes = client.get(&url).send()?.error_for_status()?.bytes()?.to_vec();
    let got = sha256_hex(&bytes);
    if got != pkg.sha256 {
        bail!(
            "{url} の SHA-256 が違います（期待 {}、実際 {got}）。版を上げた時は xtask の値も直してください",
            pkg.sha256
        );
    }
    fs::create_dir_all(cache)?;
    fs::write(&path, &bytes)?;
    Ok(bytes)
}

/// zip（nupkg）の中のファイルを、名前で取り出す。
fn unpack(archive: &[u8], names: &[&str]) -> Result<HashMap<String, Vec<u8>>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))?;
    let mut found = HashMap::new();
    for name in names {
        let mut entry = zip.by_name(name).with_context(|| format!("パッケージに {name} がありません"))?;
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes)?;
        found.insert((*name).to_owned(), bytes);
    }
    Ok(found)
}

/// zip の中の名前と中身。
type Files = Vec<(String, Vec<u8>)>;

/// Windows ML の DLL と、そのライセンスの文書（license.txt・ThirdPartyNotices.txt）。
fn winml_files(cache: &Path) -> Result<(Files, Files)> {
    let nupkg = fetch(&WINML, cache)?;
    let dll_paths: Vec<String> = WINML_DLLS.iter().map(|d| format!("{WINML_NATIVE}/{d}")).collect();
    let mut names: Vec<&str> = dll_paths.iter().map(String::as_str).collect();
    names.extend(["license.txt", "ThirdPartyNotices.txt"]);
    let mut files = unpack(&nupkg, &names)?;
    let mut take = |name: &str| files.remove(name).expect("unpack で取った");
    let dlls = WINML_DLLS.iter().zip(&dll_paths).map(|(d, p)| ((*d).to_owned(), take(p))).collect();
    let notices = vec![
        ("WindowsML-license.txt".to_owned(), take("license.txt")),
        ("WindowsML-ThirdPartyNotices.txt".to_owned(), take("ThirdPartyNotices.txt")),
    ];
    Ok((dlls, notices))
}

fn winml(into: Option<PathBuf>) -> Result<()> {
    let meta = metadata(None)?;
    let target = target_dir(&meta)?;
    let into = match into {
        Some(dir) => dir,
        None if host()?.contains("windows") => target.join("debug"),
        None => target.join(WINDOWS).join("debug"),
    };
    let (dlls, _) = winml_files(&target.join("xtask"))?;
    fs::create_dir_all(&into)?;
    for (name, bytes) in dlls {
        fs::write(into.join(&name), bytes)?;
    }
    eprintln!(
        "Windows ML {} の DLL を {} に置きました（Microsoft のライセンスに従います: パッケージの license.txt）",
        WINML.version,
        into.display()
    );
    Ok(())
}

fn dist(target: Option<String>) -> Result<()> {
    let host = host()?;
    let target = target.unwrap_or_else(|| host.clone());
    let (platform, exe) = platform(&target)?;

    // 作る
    let mut build = cargo();
    if target == WINDOWS && !host.contains("windows") {
        build.arg("xwin");
    } else if target == MAC && !host.contains("apple") {
        bail!("Mac の実行ファイルは Mac でだけ作れます（GitHub Actions の release.yml が作ります）");
    }
    build.args(["build", "--release", "--locked", "--package", "aidro", "--target", &target]);
    status(build)?;

    let meta = metadata(Some(&target))?;
    let target_dir = target_dir(&meta)?;
    let root_id = package_id(&meta, "aidro")?;
    let version = package(&meta, &root_id)?["version"].as_str().context("aidro の版がありません")?.to_owned();
    let cache = target_dir.join("xtask");
    let repo = root();

    // zip に入れる物（中の場所, 中身, 実行できるか）
    let mut files: Vec<(String, Vec<u8>, bool)> = Vec::new();
    let exe_path = target_dir.join(&target).join("release").join(exe);
    files.push((
        exe.to_owned(),
        fs::read(&exe_path).with_context(|| format!("{} がありません", exe_path.display()))?,
        true,
    ));
    let notices = if target == WINDOWS {
        let (dlls, notices) = winml_files(&cache)?;
        files.extend(dlls.into_iter().map(|(n, b)| (n, b, false)));
        notices
    } else {
        let nupkg = fetch(&ORT_NOTICES, &cache)?;
        let mut found = unpack(&nupkg, &["LICENSE.txt", "ThirdPartyNotices.txt"])?;
        vec![
            ("ONNXRuntime-LICENSE.txt".to_owned(), found.remove("LICENSE.txt").expect("取った")),
            ("ONNXRuntime-ThirdPartyNotices.txt".to_owned(), found.remove("ThirdPartyNotices.txt").expect("取った")),
        ]
    };
    let dist_files = repo.join("crates/aidro/dist");
    files.push(("README.txt".to_owned(), fs::read(dist_files.join("README.txt"))?, false));
    files.push((".env.example".to_owned(), fs::read(dist_files.join(".env.example"))?, false));
    for (name, bytes) in notices {
        files.push((format!("licenses/{name}"), bytes, false));
    }
    // AI.dro 自体（MIT と Apache-2.0 のどちらか）
    files.push(("licenses/AI.dro-LICENSE-MIT.txt".to_owned(), fs::read(repo.join("LICENSE-MIT"))?, false));
    files.push(("licenses/AI.dro-LICENSE-APACHE.txt".to_owned(), fs::read(repo.join("LICENSE-APACHE"))?, false));
    files.push((
        "licenses/M-PLUS-1p-OFL.txt".to_owned(),
        fs::read(repo.join("crates/aidro/ui/static/fonts/m-plus-1p/LICENSE"))?,
        false,
    ));
    // 実行ファイルに入る ONNX の型（build.rs が crates/aidro/proto/onnx.proto から作る）
    files.push((
        "licenses/ONNX-proto-LICENSE.txt".to_owned(),
        fs::read(repo.join("crates/aidro/proto/LICENSE"))?,
        false,
    ));
    files.push(("licenses/rust-crates.txt".to_owned(), crate_licenses(&meta, &root_id)?.into_bytes(), false));

    // 書く（フォルダーを 1 段かぶせない: Windows の「すべて展開」は zip の名前のフォルダーを作るので）
    let out_dir = target_dir.join("dist");
    fs::create_dir_all(&out_dir)?;
    let name = zip_name(&version, platform);
    let zip_path = out_dir.join(&name);
    let mut zip = zip::ZipWriter::new(fs::File::create(&zip_path)?);
    for (path, bytes, executable) in &files {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(if *executable { 0o755 } else { 0o644 })
            .large_file(bytes.len() > u32::MAX as usize);
        zip.start_file(path.as_str(), options)?;
        zip.write_all(bytes)?;
    }
    zip.finish()?;

    let hash = sha256_hex(&fs::read(&zip_path)?);
    fs::write(out_dir.join(format!("{name}.sha256")), format!("{hash}  {name}\n"))?;
    let size = fs::metadata(&zip_path)?.len();
    eprintln!("作りました: {}（{:.1} MB、SHA-256 {hash}）", zip_path.display(), size as f64 / 1e6);
    for (path, bytes, _) in &files {
        eprintln!("  {path}（{} KB）", bytes.len() / 1024);
    }
    Ok(())
}

/// 配る target の名前（zip の名前に入れる）と、実行ファイルの名前。
fn platform(target: &str) -> Result<(&'static str, &'static str)> {
    Ok(match target {
        WINDOWS => ("windows-x64", "aidro.exe"),
        MAC => ("macos-arm64", "aidro"),
        other => bail!("配るのは {WINDOWS}（Windows）と {MAC}（Mac）だけです（指定: {other}）"),
    })
}

fn zip_name(version: &str, platform: &str) -> String {
    format!("aidro-{version}-{platform}.zip")
}

/// 推論の実行環境を読み込めた時に、aidro --check がログに書く言葉（crates/aidro/src/main.rs）。
const RUNTIME_LOADED: &str = "推論の実行環境を読み込めました";

fn check_dist(target: Option<String>) -> Result<()> {
    let target = match target {
        Some(t) => t,
        None => host()?,
    };
    let (platform, exe) = platform(&target)?;
    let meta = metadata(None)?;
    let target_dir = target_dir(&meta)?;
    let version = package(&meta, &package_id(&meta, "aidro")?)?["version"].as_str().unwrap_or_default().to_owned();
    let zip_path = target_dir.join("dist").join(zip_name(&version, platform));
    let dir = target_dir.join("xtask").join("check-dist");
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    let file = fs::File::open(&zip_path)
        .with_context(|| format!("{} がありません（先に cargo xtask dist）", zip_path.display()))?;
    zip::ZipArchive::new(file)?.extract(&dir)?;
    eprintln!("{} を {} に展開しました", zip_path.display(), dir.display());

    // 配った物と同じに動かす（置き場は実行ファイルの隣。LLM の値は渡さない）
    let run = |arg: &str| -> Result<(Option<i32>, String)> {
        let out = Command::new(dir.join(exe))
            .arg(arg)
            .current_dir(&dir)
            .env_remove("LLM_BASE_URL")
            .env_remove("LLM_API_KEY")
            .stdin(std::process::Stdio::null())
            .output()
            .with_context(|| format!("{exe} {arg} を動かせません"))?;
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        eprintln!(
            "> {exe} {arg}（終わりの番号 {:?}）
{text}",
            out.status.code()
        );
        Ok((out.status.code(), text))
    };
    let (code, text) = run("--version")?;
    if code != Some(0) || !text.contains(&version) {
        bail!("{exe} --version が版 {version} を出しません");
    }
    let (code, _) = run("--check")?;
    // ログは logs/ の日ごとのファイル（aidro.<日付>.log）
    let log: String = fs::read_dir(dir.join("logs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| fs::read_to_string(e.path()).ok())
        .collect();
    if !log.contains(RUNTIME_LOADED) {
        bail!("{exe} --check のログに「{RUNTIME_LOADED}」がありません（推論の実行環境を読み込めていない）");
    }
    match code {
        Some(0) => eprintln!("通りました: この PC で動きます"),
        Some(4) => eprintln!(
            "通りました: 推論の実行環境は読み込めました（この PC は GPU が無い・足りないので、起動はしません）"
        ),
        other => bail!("{exe} --check が {other:?} で終わりました（0 か 4 のはず）"),
    }
    Ok(())
}

fn package_id(meta: &Value, name: &str) -> Result<String> {
    let members = meta["workspace_members"].as_array().context("workspace_members がありません")?;
    members
        .iter()
        .filter_map(Value::as_str)
        .find(|id| package(meta, id).is_ok_and(|p| p["name"] == name))
        .map(str::to_owned)
        .with_context(|| format!("ワークスペースに {name} がありません"))
}

fn package<'a>(meta: &'a Value, id: &str) -> Result<&'a Value> {
    meta["packages"]
        .as_array()
        .and_then(|list| list.iter().find(|p| p["id"] == id))
        .with_context(|| format!("cargo metadata に {id} がありません"))
}

/// ライセンスの文書を、パッケージの根ではない所に置いているクレート（名前, パッケージの中の場所）。
/// openh264-sys2 は、中に入れた OpenH264（Cisco。BSD-2-Clause。実行ファイルに入る）の文書を upstream/ に置いている。
/// ring は、中に入れた fiat-crypto（third_party/fiat）と once_cell の写し（src/polyfill/once_cell）の文書を置いている。
const NESTED_LICENSES: [(&str, &str); 4] = [
    ("openh264-sys2", "upstream/LICENSE"),
    ("ring", "third_party/fiat/LICENSE"),
    ("ring", "src/polyfill/once_cell/LICENSE-APACHE"),
    ("ring", "src/polyfill/once_cell/LICENSE-MIT"),
];

/// 実行ファイルに入る（通常の依存をたどった）クレートの一覧と、各クレートのライセンスの文書。
/// 同じ文書は 1 度だけ書き、使うクレートを並べる。
fn crate_licenses(meta: &Value, root_id: &str) -> Result<String> {
    let nodes: HashMap<&str, &Value> = meta["resolve"]["nodes"]
        .as_array()
        .context("cargo metadata に resolve がありません")?
        .iter()
        .filter_map(|n| Some((n["id"].as_str()?, n)))
        .collect();
    let members: BTreeSet<&str> =
        meta["workspace_members"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();

    let mut seen = BTreeSet::new();
    let mut stack = vec![root_id];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let deps = nodes.get(id).and_then(|n| n["deps"].as_array()).into_iter().flatten();
        for dep in deps {
            // 通常の依存（kind が null）だけ。dev・build の依存は実行ファイルに入らない
            let normal = dep["dep_kinds"].as_array().is_some_and(|kinds| kinds.iter().any(|k| k["kind"].is_null()));
            if normal && let Some(pkg) = dep["pkg"].as_str() {
                stack.push(pkg);
            }
        }
    }

    let mut crates: Vec<(String, String, String, PathBuf, Option<String>)> = Vec::new();
    for id in seen.iter().filter(|id| !members.contains(**id)) {
        let p = package(meta, id)?;
        let text = |key: &str| p[key].as_str().unwrap_or_default().to_owned();
        let dir = PathBuf::from(text("manifest_path")).parent().map(Path::to_owned).unwrap_or_default();
        crates.push((
            text("name"),
            text("version"),
            text("license"),
            dir,
            p["license_file"].as_str().map(str::to_owned),
        ));
    }
    crates.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));

    let mut out = String::from(
        "AI.dro の実行ファイルに入っている Rust のクレートと、そのライセンス\n\
         （cargo xtask dist が Cargo.lock から作った物）\n\n== 一覧 ==\n",
    );
    // 文書の中身 → それを持つクレート
    let mut texts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut missing = Vec::new();
    for (name, version, license, dir, license_file) in &crates {
        out.push_str(&format!("{name} {version}  {}\n", if license.is_empty() { "（不明）" } else { license }));
        let mut paths: BTreeSet<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let upper = p.file_name().unwrap_or_default().to_string_lossy().to_uppercase();
                p.is_file()
                    && ["LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE"]
                        .iter()
                        .any(|s| upper.starts_with(s))
            })
            .collect();
        if let Some(file) = license_file {
            paths.insert(dir.join(file));
        }
        for (crate_name, file) in NESTED_LICENSES {
            if crate_name == name && dir.join(file).is_file() {
                paths.insert(dir.join(file));
            }
        }
        if paths.is_empty() {
            missing.push(format!("{name} {version}（{license}）"));
        }
        for path in paths {
            let text = String::from_utf8_lossy(&fs::read(&path)?).replace("\r\n", "\n").trim().to_owned();
            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            texts.entry(text).or_default().push(format!("{name} {version}（{file}）"));
        }
    }
    if !missing.is_empty() {
        out.push_str("\nライセンスの文書がパッケージに入っていないクレート（ライセンスの種類は上の一覧のとおり）:\n");
        for m in &missing {
            out.push_str(&format!("  {m}\n"));
        }
    }
    out.push_str("\n== ライセンスの文書 ==\n");
    let mut groups: Vec<(Vec<String>, String)> = texts.into_iter().map(|(t, users)| (users, t)).collect();
    groups.sort();
    for (users, text) in groups {
        out.push_str(&format!("\n{}\n{}\n\n{text}\n", "-".repeat(78), users.join("、")));
    }
    Ok(out)
}
