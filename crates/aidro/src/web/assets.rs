//! 画面のファイル（HTML のテンプレート・CSS・JS・フォント・ロゴ）。Python 版と同じ物を実行ファイルに埋め込む。
//! 開発（debug ビルド）では、埋め込まずにその場で読むので、直したら再読み込みだけで反映される（テンプレートは再起動）。

use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use minijinja::value::Kwargs;
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "ui/static"]
pub struct Static;

#[derive(RustEmbed)]
#[folder = "ui/templates"]
pub struct Templates;

/// Flask の url_for と同じ呼び方で、URL を返す（テンプレートを Python 版と同じ物にするため）。
/// 自分で作った URL なので、HTML の escape をしない（minijinja は "/" も &#x2f; にするため）。
fn url_for(endpoint: &str, kwargs: Kwargs) -> Result<minijinja::Value, minijinja::Error> {
    let url = match endpoint {
        "static" => {
            let filename: String = kwargs.get("filename")?;
            format!("/static/{filename}")
        }
        "tello.index" => "/".to_owned(),
        "tello.video_feed" => "/video_feed".to_owned(),
        other => {
            return Err(minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                format!("url_for: 知らない行き先です: {other}"),
            ));
        }
    };
    kwargs.assert_all_used()?;
    Ok(minijinja::Value::from_safe_string(url))
}

pub fn templates() -> minijinja::Environment<'static> {
    let mut env = minijinja::Environment::new();
    env.set_loader(|name| Ok(Templates::get(name).map(|f| String::from_utf8_lossy(&f.data).into_owned())));
    env.add_function("url_for", url_for);
    env
}

/// /static/{path}: 中身の SHA-256 を ETag にし、変わっていなければ 304 を返す。
pub async fn static_file(Path(path): Path<String>, headers: HeaderMap) -> Response {
    let Some(file) = Static::get(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = format!("\"{}\"", hex::encode(file.metadata.sha256_hash()));
    let fresh = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str());
    let mut response = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mime = mime_guess::from_path(&path).first_or_octet_stream();
        let mut r = Body::from(file.data.into_owned()).into_response();
        if let Ok(v) = HeaderValue::from_str(mime.as_ref()) {
            r.headers_mut().insert(header::CONTENT_TYPE, v);
        }
        r
    };
    let h = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}
