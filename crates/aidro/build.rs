//! Windows: 実行ファイルに manifest を入れる（embed-manifest の既定の内容）。
//!
//! 主な目的は、プロセスの文字コード（ANSI のコード ページ）を UTF-8 にすること。そうしないと、onnxruntime.dll・
//! DirectML の誤りの文（Windows が「パラメーターが間違っています。」などを CP932 で作る）が、ログで文字化けする
//! （2026-12-05 に実機で起きた）。ほかに、長いパスへの対応・UAC の昇格を求めない、なども入る。

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("AI.dro")).expect("manifest を入れられません");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
