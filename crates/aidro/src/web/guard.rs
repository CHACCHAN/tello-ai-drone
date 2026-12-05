//! ほかのサイトからの要求を断る（機体を動かす API を、開いている別のページから叩かせない）。
//!
//! - この PC の画面（http）は、Host が localhost・127.0.0.1・[::1] の時だけ答える（DNS リバインディング:
//!   悪いサイトの名前を 127.0.0.1 に向け直して、同じ「サイト」として API を読む・叩く手を防ぐ）。
//! - Origin があれば、開いている画面と同じ所（scheme://Host）でなければ断る（CSRF と、ほかのサイトからの WebSocket）。
//! - Sec-Fetch-Site がほかのサイトなら断る（Origin の付かない img・video でも、映像を出させない）。
//!   ただし、リンクやブックマークから画面を開く（GET のナビゲーション）のは通す。
//! - どの答えにも、ほかのサイトの枠（iframe）に入れない・ほかのサイトに読ませない、の印を付ける。

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// どの入口か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// この PC の画面（http://localhost:port）
    Local,
    /// ほかの PC から（https://IP:port+1）
    Lan,
}

impl Entry {
    fn scheme(self) -> &'static str {
        match self {
            Self::Local => "http",
            Self::Lan => "https",
        }
    }
}

pub async fn same_origin(State(entry): State<Entry>, request: Request, next: Next) -> Response {
    if let Err(why) = allowed(entry, request.method(), request.uri().authority().map(|a| a.as_str()), request.headers())
    {
        tracing::warn!("{} {} を断りました: {why}", request.method(), request.uri().path());
        return (StatusCode::FORBIDDEN, why).into_response();
    }
    let mut response = next.run(request).await;
    let h = response.headers_mut();
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    // no-referrer にすると、フォームの POST の Origin が "null" になり、ログイン画面から送れない
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    response
}

fn allowed(entry: Entry, method: &Method, authority: Option<&str>, headers: &HeaderMap) -> Result<(), &'static str> {
    let get = |name: &str| one(headers, name);
    let Some(host) = get(header::HOST.as_str())?.or(authority) else { return Err("Host がありません") };
    if entry == Entry::Local && !is_loopback_host(host) {
        return Err("この画面は http://localhost:ポート で開いてください");
    }
    if let Some(origin) = get(header::ORIGIN.as_str())?
        && !origin.eq_ignore_ascii_case(&format!("{}://{host}", entry.scheme()))
    {
        return Err("ほかのサイトからの要求です");
    }
    let navigation = method == Method::GET && get("sec-fetch-mode")? == Some("navigate");
    if matches!(get("sec-fetch-site")?, Some("cross-site" | "same-site")) && !navigation {
        return Err("ほかのサイトからの要求です");
    }
    Ok(())
}

/// 見るヘッダーの値。2 つある・読めない字（ASCII の外）がある時は断る（無い物として通さない）。
fn one<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, &'static str> {
    let mut all = headers.get_all(name).iter();
    let Some(value) = all.next() else { return Ok(None) };
    if all.next().is_some() {
        return Err("同じヘッダーが 2 つあります");
    }
    value.to_str().map(Some).map_err(|_| "ヘッダーに読めない字があります")
}

/// Host（ポートは無いか、数字だけ）が、この PC を指す名前か。
fn is_loopback_host(host: &str) -> bool {
    let (name, port) = match host.strip_prefix('[') {
        Some(v6) => {
            let Some((name, rest)) = v6.split_once(']') else { return false };
            match (rest, rest.strip_prefix(':')) {
                ("", _) => (name, None),
                (_, Some(port)) => (name, Some(port)),
                (_, None) => return false, // [::1]evil
            }
        }
        None => match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host, None),
        },
    };
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    port_ok && (name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "::1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (header::HeaderName::from_static(k), HeaderValue::from_static(v))).collect()
    }

    #[test]
    fn local_entry_answers_only_loopback_names() {
        for host in ["localhost:5000", "127.0.0.1:5000", "[::1]:5000", "LOCALHOST:5000"] {
            assert_eq!(allowed(Entry::Local, &Method::GET, None, &headers(&[("host", host)])), Ok(()), "{host}");
        }
        // DNS リバインディング（悪いサイトの名前のまま 127.0.0.1 に届く）
        for host in [
            "evil.example:5000",
            "localhost.evil.example:5000",
            "192.168.1.5:5000",
            "[::1]evil.example",
            "localhost:5000@evil.example",
            "localhost:",
            "127.0.0.1:+5000",
        ] {
            assert!(allowed(Entry::Local, &Method::GET, None, &headers(&[("host", host)])).is_err(), "{host}");
        }
        assert!(allowed(Entry::Local, &Method::GET, None, &HeaderMap::new()).is_err());
        // HTTP/2 では Host の代わりに :authority
        assert_eq!(allowed(Entry::Local, &Method::GET, Some("localhost:5000"), &HeaderMap::new()), Ok(()));
    }

    #[test]
    fn other_origins_are_refused() {
        let ok = headers(&[("host", "localhost:5000"), ("origin", "http://localhost:5000")]);
        assert_eq!(allowed(Entry::Local, &Method::POST, None, &ok), Ok(()));
        for origin in ["https://evil.example", "null", "http://localhost:5001", "https://localhost:5000"] {
            let mut h = headers(&[("host", "localhost:5000")]);
            h.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            assert!(allowed(Entry::Local, &Method::POST, None, &h).is_err(), "{origin}");
        }
        let lan = headers(&[("host", "192.168.1.5:5001"), ("origin", "https://192.168.1.5:5001")]);
        assert_eq!(allowed(Entry::Lan, &Method::POST, None, &lan), Ok(()));
        let lan_http = headers(&[("host", "192.168.1.5:5001"), ("origin", "http://192.168.1.5:5001")]);
        assert!(allowed(Entry::Lan, &Method::POST, None, &lan_http).is_err());
    }

    #[test]
    fn cross_site_fetches_are_refused_but_navigation_is_not() {
        let img =
            headers(&[("host", "localhost:5000"), ("sec-fetch-site", "cross-site"), ("sec-fetch-mode", "no-cors")]);
        assert!(allowed(Entry::Local, &Method::GET, None, &img).is_err());
        let link =
            headers(&[("host", "localhost:5000"), ("sec-fetch-site", "cross-site"), ("sec-fetch-mode", "navigate")]);
        assert_eq!(allowed(Entry::Local, &Method::GET, None, &link), Ok(()));
        // フォームの POST はナビゲーションでも断る
        assert!(allowed(Entry::Local, &Method::POST, None, &link).is_err());
        let own = headers(&[("host", "localhost:5000"), ("sec-fetch-site", "same-origin"), ("sec-fetch-mode", "cors")]);
        assert_eq!(allowed(Entry::Local, &Method::POST, None, &own), Ok(()));
    }

    #[test]
    fn unreadable_or_repeated_headers_are_refused() {
        // 読めない字の Origin を「無い」として通さない
        let mut h = headers(&[("host", "localhost:5000")]);
        h.insert(header::ORIGIN, HeaderValue::from_bytes(b"http://\xe6\x82\xaa").unwrap());
        assert!(allowed(Entry::Local, &Method::POST, None, &h).is_err());
        // 2 つ目の Sec-Fetch-Site で、1 つ目の cross-site を隠さない
        let mut h = headers(&[("host", "localhost:5000")]);
        h.append("sec-fetch-site", HeaderValue::from_static("same-origin"));
        h.append("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(allowed(Entry::Local, &Method::POST, None, &h).is_err());
        assert_eq!(allowed(Entry::Local, &Method::GET, None, &headers(&[("host", "localhost")])), Ok(()));
    }
}
