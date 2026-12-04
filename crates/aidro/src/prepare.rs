//! 起動に要るファイル（推論のモデル。一覧は models.rs）を揃える。
//!
//! 無い・SHA-256 が合わないファイルだけを、取得元からダウンロードする。受け取りは「名前.part」に書き、
//! SHA-256 が合った時だけ本当の名前に変える（途中で切れたファイルを使わない）。
//! 推論の実行環境（Windows ML の DLL）は Release の zip に入っているので、ここでは取らない。

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{models, paths};

/// 通信のタイムアウト（つながるまでと、受け取りが途切れてから諦めるまで）。
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Item {
    pub dest: PathBuf,
    pub sha256: &'static str,
    pub url: &'static str,
}

impl Item {
    fn name(&self) -> String {
        self.dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// 揃えるファイルの一覧。
pub fn items(base: &Path) -> Vec<Item> {
    models::all().iter().map(|f| Item { dest: f.at(base), sha256: f.sha256, url: f.url }).collect()
}

/// これより小さいファイルは、進み具合を出さない（すぐ終わり、0.0 MB の行が並ぶだけになる）。
const PROGRESS_MIN_BYTES: u64 = 10_000_000;

/// 受け取りの進み具合を 10% ごとに記録する。
struct Progress {
    name: String,
    shown: Option<u64>,
}

impl Progress {
    fn show(&mut self, done: u64, total: Option<u64>) {
        let Some(total) = total.filter(|t| *t >= PROGRESS_MIN_BYTES) else { return };
        let percent = done.saturating_mul(100) / total;
        if self.shown != Some(percent / 10) {
            self.shown = Some(percent / 10);
            tracing::info!("  {}: {percent:3}%  {:.1} / {:.1} MB", self.name, done as f64 / 1e6, total as f64 / 1e6);
        }
    }
}

async fn sha256_of(path: &Path) -> Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<String> {
        use std::io::Read;
        let mut file = std::fs::File::open(&path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0; 1 << 20];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hex::encode(hasher.finalize()))
    })
    .await?
}

fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// 中身の SHA-256 を確かめてから、dest に置く。
async fn place(item: &Item, part: &Path, actual: String) -> Result<()> {
    if actual != item.sha256 {
        let _ = tokio::fs::remove_file(part).await;
        bail!(
            "{} の SHA-256 が合いません（受け取った物は {actual}）。取得元が変わったか、通信が途中で壊れました。もう一度起動してください",
            item.name()
        );
    }
    tokio::fs::rename(part, &item.dest).await.with_context(|| format!("{} を置けません", paths::show(&item.dest)))
}

async fn download(client: &reqwest::Client, item: &Item) -> Result<()> {
    let part = part_of(&item.dest);
    let response = client
        .get(item.url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .with_context(|| format!("{} から受け取れません", item.url))?;
    let total = response.content_length();
    let mut progress = Progress { name: item.name(), shown: None };
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    let mut done = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.with_context(|| format!("{} からの受け取りが途切れました", item.url))?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        progress.show(done, total);
    }
    file.flush().await?;
    drop(file);
    place(item, &part, hex::encode(hasher.finalize())).await
}

/// 揃っていないファイルをダウンロードする。Err は揃わなかったファイルごとの説明。
pub async fn ensure(items: &[Item]) -> Result<(), Vec<String>> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("aidro/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
        .build()
        .map_err(|e| vec![format!("通信の用意ができません: {e}")])?;
    let mut problems = Vec::new();
    for item in items {
        let shown = paths::show(&item.dest);
        if item.dest.is_file() {
            match sha256_of(&item.dest).await {
                Ok(actual) if actual == item.sha256 => {
                    tracing::debug!("{shown}: 揃っています（SHA-256 一致）");
                    continue;
                }
                Ok(_) => tracing::warn!("{shown}: SHA-256 が合わないので、取り直します"),
                Err(e) => tracing::warn!("{shown}: 読めないので、取り直します（{e}）"),
            }
        }
        if let Some(dir) = item.dest.parent()
            && let Err(e) = tokio::fs::create_dir_all(dir).await
        {
            problems.push(format!("{} を作れません: {e}", paths::show(dir)));
            continue;
        }
        tracing::info!("{shown} を取得します: {}", item.url);
        match download(&client, item).await {
            Ok(()) => tracing::info!("{shown} を置きました"),
            Err(e) => problems.push(format!("{shown} を取得できません: {e:#}")),
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_wrong_hash_and_keeps_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let item = Item { dest: tmp.path().join("m.onnx"), sha256: "0", url: "" };
        let part = tmp.path().join("m.onnx.part");
        std::fs::write(&part, b"x").unwrap();
        let err = place(&item, &part, "1".repeat(64)).await.unwrap_err().to_string();
        assert!(err.contains("SHA-256 が合いません"), "{err}");
        assert!(!part.exists() && !item.dest.exists());
    }
}
