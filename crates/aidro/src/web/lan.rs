//! ほかの PC から使う（config.toml の [web] lan = true）。
//!
//! - HTTPS（この PC で作った証明書。置き場の tls/）。声の入力（Web Speech API）は、localhost か HTTPS でだけ使えるため。
//!   証明書は置いておき、次の起動でも同じ物を使う（起動ごとに作ると、ブラウザーが毎回警告を出すため）。
//!   この PC の IP が変わって証明書に無くなった時だけ、作り直す。
//! - 起動ごとのパスワード（ターミナルにだけ出す。ログのファイルには書かない）。合ったら cookie（HttpOnly・Secure・SameSite=Strict）を渡し、
//!   それが無い要求は断る。パスワードの入力ミスは、相手の IP ごとに数え、続いたらしばらく受けない。

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form, Json};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use rand::Rng as _;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq as _;

use crate::paths;

/// 証明書を置くフォルダー（置き場の中）。
pub const CERT_DIR: &str = "tls";
const CERT_FILE: &str = "cert.pem";
const KEY_FILE: &str = "key.pem";
/// ログインした画面に渡す cookie の名前。
const COOKIE: &str = "aidro_session";
/// パスワードの字。見間違えやすい字（0 と o、1 と l と i）を外した 31 字。4 字ずつ 3 組（約 59 ビット）。
const PASSWORD_CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
const PASSWORD_GROUPS: usize = 3;
const PASSWORD_GROUP_LEN: usize = 4;
/// 同じ IP からの入力ミスが、これだけ続いたら
const MAX_WRONG: u32 = 5;
/// この間はパスワードを受けない（最後の入力ミスから数える）
const LOCKOUT: Duration = Duration::from_secs(60);
/// 覚えておく画面（cookie）の数。超えたら古い物から忘れる（その画面はログインし直す）
const MAX_SESSIONS: usize = 32;

/// パスワードと、ログインした画面。
pub struct Gate {
    /// 打つ形（"abcd-efgh-jkmn"）
    password: String,
    sessions: Mutex<Vec<[u8; 32]>>,
    wrong: Mutex<HashMap<IpAddr, Wrong>>,
}

struct Wrong {
    count: u32,
    last: Instant,
}

/// パスワードを確かめた結果。
#[derive(Debug, PartialEq, Eq)]
enum Check {
    /// 合った（cookie に入れる値）
    Ok(String),
    Wrong,
    /// 入力ミスが続いたので、しばらく受けない（あと何秒）
    Locked(u64),
}

impl Gate {
    pub fn new() -> Self {
        let mut rng = rand::rng();
        let groups: Vec<String> = (0..PASSWORD_GROUPS)
            .map(|_| {
                (0..PASSWORD_GROUP_LEN)
                    .map(|_| char::from(PASSWORD_CHARS[rng.random_range(0..PASSWORD_CHARS.len())]))
                    .collect()
            })
            .collect();
        Self::with_password(groups.join("-"))
    }

    fn with_password(password: String) -> Self {
        Self { password, sessions: Mutex::new(Vec::new()), wrong: Mutex::new(HashMap::new()) }
    }

    /// ターミナルに出すパスワード。
    pub fn password(&self) -> &str {
        &self.password
    }

    fn check(&self, from: IpAddr, typed: &str, now: Instant) -> Check {
        let mut wrong = self.wrong.lock().unwrap_or_else(PoisonError::into_inner);
        wrong.retain(|_, w| now.saturating_duration_since(w.last) < LOCKOUT);
        if let Some(w) = wrong.get(&from)
            && w.count >= MAX_WRONG
        {
            return Check::Locked((LOCKOUT - now.saturating_duration_since(w.last)).as_secs().max(1));
        }
        // 大文字・小文字と、区切り（- と空白）は問わない
        let normalize =
            |s: &str| s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
        if bool::from(normalize(typed).as_bytes().ct_eq(normalize(&self.password).as_bytes())) {
            wrong.remove(&from);
            let token: [u8; 32] = rand::rng().random();
            let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            if sessions.len() >= MAX_SESSIONS {
                sessions.remove(0);
            }
            sessions.push(token);
            return Check::Ok(hex::encode(token));
        }
        let w = wrong.entry(from).or_insert(Wrong { count: 0, last: now });
        w.count += 1;
        w.last = now;
        Check::Wrong
    }

    /// cookie の値が、ログインした画面の物か。
    fn admits(&self, cookie: Option<&str>) -> bool {
        let Some(token) = cookie.and_then(|c| <[u8; 32]>::try_from(hex::decode(c).ok()?).ok()) else { return false };
        let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.iter().fold(subtle::Choice::from(0), |found, s| found | s.ct_eq(&token)).into()
    }
}

/// ほかの PC から開く時の名前（この PC の LAN の IPv4。ターミナルに URL として出し、証明書にも入れる）。
pub fn addresses() -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback() && !i.is_link_local() && i.ip().is_ipv4())
        .map(|i| i.ip())
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

/// HTTPS の設定。置き場の tls/ の証明書が、今の名前（IP と localhost）を全部含んでいれば、それを使う。無い・足りない時は作り直す。
pub fn tls(base: &Path, ips: &[IpAddr]) -> Result<rustls::ServerConfig> {
    let mut names: Vec<String> = ips.iter().map(ToString::to_string).collect();
    names.push("localhost".to_owned());
    let dir = base.join(CERT_DIR);
    let (cert, key) = match read_cert(&dir) {
        Some((cert, key)) if covers(&cert, &names) => (cert, key),
        _ => {
            tracing::info!(
                "ほかの PC から開くための証明書を作ります（{}。名前: {}）",
                paths::show(&dir),
                names.join("・")
            );
            make_cert(&dir, names)?
        }
    };
    // ring にする（aws-lc-rs は C の組み立て（cmake など）が要り、Windows・Mac 向けを作るのが重くなる）。耐量子の鍵交換は無いが、
    // 同じ LAN の中で、この起動のパスワードと画面を守るだけなので足りる
    #[allow(deprecated, reason = "ring には耐量子の鍵交換が無いという知らせ。上の訳で ring のままにする")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("TLS の版を選べません")?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .context("証明書を使えません")?;
    // HTTP/2 にしない（WebSocket を HTTP/1.1 のまま使うため）
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

fn read_cert(dir: &Path) -> Option<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let cert = CertificateDer::from_pem_file(dir.join(CERT_FILE)).ok()?;
    let key = PrivateKeyDer::from_pem_file(dir.join(KEY_FILE)).ok()?;
    Some((cert, key))
}

/// 証明書が、どの名前でも使えるか（ブラウザーと同じ確かめ方）。
fn covers(cert: &CertificateDer<'_>, names: &[String]) -> bool {
    let Ok(cert) = webpki::EndEntityCert::try_from(cert) else { return false };
    names.iter().all(|name| {
        ServerName::try_from(name.as_str()).is_ok_and(|n| cert.verify_is_valid_for_subject_name(&n).is_ok())
    })
}

fn make_cert(dir: &Path, names: Vec<String>) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let key = rcgen::KeyPair::generate().context("証明書の鍵を作れません")?;
    let mut params = rcgen::CertificateParams::new(names).context("証明書の名前を使えません")?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "AI.dro");
    let cert = params.self_signed(&key).context("証明書を作れません")?;
    fs::create_dir_all(dir).with_context(|| format!("{} を作れません", paths::show(dir)))?;
    write_private(&dir.join(KEY_FILE), key.serialize_pem().as_bytes())?;
    fs::write(dir.join(CERT_FILE), cert.pem()).with_context(|| format!("{} に書けません", paths::show(dir)))?;
    let der =
        PrivateKeyDer::try_from(key.serialize_der()).map_err(|e| anyhow::anyhow!("証明書の鍵を使えません: {e}"))?;
    Ok((cert.der().clone(), der))
}

/// 鍵は、この PC の自分だけが読めるように書く（Unix。Windows は置き場がもう自分の物）。
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).with_context(|| format!("{} を書けません", paths::show(path)))?;
    file.write_all(bytes).with_context(|| format!("{} を書けません", paths::show(path)))
}

/// ログイン画面。
pub fn login_page(templates: &minijinja::Environment<'static>, error: Option<&str>) -> Response {
    let context = minijinja::context! { error => error };
    match templates.get_template("login.html").and_then(|t| t.render(context)) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!("ログイン画面を作れません: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        }
    }
}

#[derive(Deserialize)]
pub struct Typed {
    #[serde(default)]
    password: String,
}

/// パスワードを受ける。合えば cookie を渡して、操縦の画面へ。
pub async fn login(
    State(app): State<super::Shared>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    jar: CookieJar,
    Form(typed): Form<Typed>,
) -> Response {
    let Some(gate) = &app.gate else { return StatusCode::NOT_FOUND.into_response() };
    match gate.check(from.ip(), &typed.password, Instant::now()) {
        Check::Ok(token) => {
            tracing::info!("ほかの PC（{}）がログインしました", from.ip());
            let cookie =
                Cookie::build((COOKIE, token)).http_only(true).secure(true).same_site(SameSite::Strict).path("/");
            (jar.add(cookie), Redirect::to("/")).into_response()
        }
        Check::Wrong => {
            tracing::warn!("ほかの PC（{}）が、違うパスワードを入力しました", from.ip());
            let mut r = login_page(&app.templates, Some("パスワードが違います"));
            *r.status_mut() = StatusCode::UNAUTHORIZED;
            r
        }
        Check::Locked(secs) => {
            let mut r =
                login_page(&app.templates, Some(&format!("入力ミスが続いたため、{secs} 秒後にもう一度試してください")));
            *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            r
        }
    }
}

/// ログインした画面だけを通す（ログイン画面と、その見た目のファイルは誰でも）。
pub async fn require_login(State(app): State<super::Shared>, jar: CookieJar, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let open = path == "/login" || path.starts_with("/static/");
    let admitted = app.gate.as_ref().is_some_and(|g| g.admits(jar.get(COOKIE).map(Cookie::value)));
    if open || admitted {
        return next.run(request).await;
    }
    if request.method() == Method::GET && path == "/" {
        return Redirect::to("/login").into_response();
    }
    (
        StatusCode::UNAUTHORIZED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"ok": false, "error": "ログインしてから使ってください（画面を開き直してください）"})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 20));
    const OTHER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 30));

    #[test]
    fn password_is_three_groups_of_easy_letters() {
        let gate = Gate::new();
        let groups: Vec<&str> = gate.password().split('-').collect();
        assert_eq!(groups.len(), PASSWORD_GROUPS);
        for g in groups {
            assert_eq!(g.len(), PASSWORD_GROUP_LEN);
            assert!(g.bytes().all(|b| PASSWORD_CHARS.contains(&b)), "{g}");
        }
        assert_ne!(Gate::new().password(), gate.password(), "起動ごとに変わる");
    }

    #[test]
    fn right_password_gives_a_cookie_that_is_admitted() {
        let gate = Gate::with_password("abcd-efgh-jkmn".to_owned());
        let now = Instant::now();
        assert!(!gate.admits(None));
        assert!(!gate.admits(Some("zz")));
        assert_eq!(gate.check(HOME, "abcd-efgh-jkmx", now), Check::Wrong);
        // 大文字・区切りは問わない
        let Check::Ok(token) = gate.check(HOME, " ABCD efgh JKMN ", now) else { panic!() };
        assert!(gate.admits(Some(&token)));
        assert!(!gate.admits(Some(&hex::encode([0u8; 32]))));
    }

    #[test]
    fn repeated_wrong_guesses_lock_only_that_address() {
        let gate = Gate::with_password("abcd-efgh-jkmn".to_owned());
        let t0 = Instant::now();
        for _ in 0..MAX_WRONG {
            assert_eq!(gate.check(HOME, "nope", t0), Check::Wrong);
        }
        // 合っていても、しばらくは受けない
        assert_eq!(gate.check(HOME, "abcd-efgh-jkmn", t0), Check::Locked(LOCKOUT.as_secs()));
        // ほかの IP は受ける
        assert!(matches!(gate.check(OTHER, "abcd-efgh-jkmn", t0), Check::Ok(_)));
        assert!(matches!(gate.check(HOME, "abcd-efgh-jkmn", t0 + LOCKOUT), Check::Ok(_)));
    }

    #[test]
    fn old_sessions_are_forgotten() {
        let gate = Gate::with_password("a".to_owned());
        let now = Instant::now();
        let Check::Ok(first) = gate.check(HOME, "a", now) else { panic!() };
        for _ in 0..MAX_SESSIONS {
            assert!(matches!(gate.check(HOME, "a", now), Check::Ok(_)));
        }
        assert!(!gate.admits(Some(&first)));
    }

    #[test]
    fn certificate_is_kept_while_it_covers_the_addresses() {
        let tmp = tempfile::tempdir().unwrap();
        let ip: IpAddr = "192.168.1.20".parse().unwrap();
        tls(tmp.path(), &[ip]).unwrap();
        let first = fs::read(tmp.path().join(CERT_DIR).join(CERT_FILE)).unwrap();
        let (cert, _) = read_cert(&tmp.path().join(CERT_DIR)).unwrap();
        assert!(covers(&cert, &["192.168.1.20".to_owned(), "localhost".to_owned()]));
        assert!(!covers(&cert, &["192.168.1.21".to_owned()]));
        // 同じ IP なら、同じ証明書のまま（ブラウザーの「進む」が続く）
        tls(tmp.path(), &[ip]).unwrap();
        assert_eq!(fs::read(tmp.path().join(CERT_DIR).join(CERT_FILE)).unwrap(), first);
        // IP が変わったら作り直す
        tls(tmp.path(), &["10.0.0.5".parse().unwrap()]).unwrap();
        assert_ne!(fs::read(tmp.path().join(CERT_DIR).join(CERT_FILE)).unwrap(), first);
    }
}
