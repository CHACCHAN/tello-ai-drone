//! ビルドの前にすること。
//!
//! 1. ONNX の型: proto/onnx.proto（ONNX v1.23.0・コミット ee3ccbd の物をそのまま。Apache-2.0。proto/LICENSE）を、
//!    prost の Rust の型にする（src/onnx.rs が読み込む）。protox で読むので、protoc は要らない。
//!    bytes の欄（重みの raw_data など）は bytes::Bytes にし、読んだモデルを写す時に重みを写さない。
//! 2. Windows: 実行ファイルに manifest を入れる（embed-manifest の既定の内容）。主な目的は、プロセスの文字コード
//!    （ANSI のコード ページ）を UTF-8 にすること。そうしないと、onnxruntime.dll・DirectML の誤りの文（Windows が
//!    「パラメーターが間違っています。」などを CP932 で作る）が、ログで文字化けする（2026-12-05 に実機で起きた）。
//!    ほかに、長いパスへの対応・UAC の昇格を求めない、なども入る。

fn main() {
    let proto = "proto/onnx.proto";
    let files = protox::compile([proto], ["proto"]).expect("proto/onnx.proto を読めません");
    prost_build::Config::new().bytes(["."]).compile_fds(files).expect("ONNX の型を作れません");
    println!("cargo:rerun-if-changed={proto}");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("AI.dro")).expect("manifest を入れられません");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
