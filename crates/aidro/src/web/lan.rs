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
/// 証明書と鍵（1 つのファイル。鍵があるので、自分だけが読める）
const CERT_FILE: &str = "aidro.pem";
/// 証明書の期限（日）。macOS・iOS は、825 日を超える TLS の証明書を受けない
const CERT_DAYS: i64 = 365;
/// 作ってからこれだけ過ぎたら、期限の前に作り直す（ブラウザーの警告は、その時にもう一度出る）
const CERT_RENEW: Duration = Duration::from_secs(300 * 24 * 60 * 60);
/// ログインした画面に渡す cookie の名前。__Host- は、Secure・Path=/・Domain なしでなければブラウザーが受けない
/// （同じ LAN のほかの名前やサブドメインから、上書き・持ち込みをさせない）。
const COOKIE: &str = "__Host-aidro_session";
/// ログインの有効な時間。過ぎたらログインし直す（起動ごとにも切れる）
const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// 受けるパスワードの長さの上限（これより長い入力は、比べずに入力ミス）
const MAX_TYPED: usize = 64;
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
    /// ログインした画面の値と、ログインした時
    sessions: Mutex<Vec<([u8; 32], Instant)>>,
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
        // 大文字・小文字と、区切り（- と空白）は問わない（比べる形にしてから、ロックを取る）
        let normalize =
            |s: &str| s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
        let right = typed.len() <= MAX_TYPED
            && bool::from(normalize(typed).as_bytes().ct_eq(normalize(&self.password).as_bytes()));
        let mut wrong = self.wrong.lock().unwrap_or_else(PoisonError::into_inner);
        wrong.retain(|_, w| now.saturating_duration_since(w.last) < LOCKOUT);
        if let Some(w) = wrong.get(&from)
            && w.count >= MAX_WRONG
        {
            return Check::Locked((LOCKOUT - now.saturating_duration_since(w.last)).as_secs().max(1));
        }
        if right {
            wrong.remove(&from);
            let token: [u8; 32] = rand::rng().random();
            let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            sessions.retain(|(_, at)| now.saturating_duration_since(*at) < SESSION_TTL);
            if sessions.len() >= MAX_SESSIONS {
                sessions.remove(0);
            }
            sessions.push((token, now));
            return Check::Ok(hex::encode(token));
        }
        let w = wrong.entry(from).or_insert(Wrong { count: 0, last: now });
        w.count += 1;
        w.last = now;
        Check::Wrong
    }

    /// cookie の値が、ログインした画面の物か。
    fn admits(&self, cookie: Option<&str>, now: Instant) -> bool {
        let Some(token) = cookie.and_then(|c| <[u8; 32]>::try_from(hex::decode(c).ok()?).ok()) else { return false };
        let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions
            .iter()
            .filter(|(_, at)| now.saturating_duration_since(*at) < SESSION_TTL)
            .fold(subtle::Choice::from(0), |found, (s, _)| found | s.ct_eq(&token))
            .into()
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

/// HTTPS の設定。置き場の tls/ の証明書が、今の名前（IP と localhost）を全部含み、期限まで余裕があれば、それを使う。
/// 無い・足りない・古い・読めない・使えない時は作り直す。
pub fn tls(base: &Path, ips: &[IpAddr]) -> Result<rustls::ServerConfig> {
    let mut names: Vec<String> = ips.iter().map(ToString::to_string).collect();
    names.push("localhost".to_owned());
    let path = base.join(CERT_DIR).join(CERT_FILE);
    if let Some((cert, key)) = read_cert(&path).filter(|(cert, _)| covers(cert, &names) && !due(&path)) {
        match server_config(cert, key) {
            Ok(config) => return Ok(config),
            Err(e) => tracing::warn!("置いてある証明書を使えないので、作り直します: {e:#}"),
        }
    }
    tracing::info!("ほかの PC から開くための証明書を作ります（{}。名前: {}）", paths::show(&path), names.join("・"));
    let (cert, key) = make_cert(&path, names)?;
    server_config(cert, key)
}

fn server_config(cert: CertificateDer<'static>, key: PrivateKeyDer<'static>) -> Result<rustls::ServerConfig> {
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

/// 証明書と鍵（1 つのファイル。組が食い違わない）。
fn read_cert(path: &Path) -> Option<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let cert = CertificateDer::from_pem_file(path).ok()?;
    let key = PrivateKeyDer::from_pem_file(path).ok()?;
    Some((cert, key))
}

/// 作ってから CERT_RENEW を過ぎたか（期限の前に作り直す。ファイルの時刻で見る）。
fn due(path: &Path) -> bool {
    let age = fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    age.is_none_or(|age| age >= CERT_RENEW)
}

/// 証明書が、どの名前でも使えるか（ブラウザーと同じ確かめ方）。
fn covers(cert: &CertificateDer<'_>, names: &[String]) -> bool {
    let Ok(cert) = webpki::EndEntityCert::try_from(cert) else { return false };
    names.iter().all(|name| {
        ServerName::try_from(name.as_str()).is_ok_and(|n| cert.verify_is_valid_for_subject_name(&n).is_ok())
    })
}

/// 自己署名の証明書を作り、鍵と 1 つのファイルに書く。ブラウザー（とくに macOS・iOS）が受ける形にする:
/// 期限は 1 年（825 日より短く）・用途は TLS のサーバー（serverAuth）・鍵の使い道はデジタル署名。
fn make_cert(path: &Path, names: Vec<String>) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let key = rcgen::KeyPair::generate().context("証明書の鍵を作れません")?;
    let mut params = rcgen::CertificateParams::new(names).context("証明書の名前を使えません")?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "AI.dro");
    let today = jiff::Zoned::now().date();
    let ymd = |d: jiff::civil::Date| {
        rcgen::date_time_ymd(i32::from(d.year()), d.month().unsigned_abs(), d.day().unsigned_abs())
    };
    // 前の日から（この PC と相手の時計が少しずれていても、まだ始まっていない証明書にしない）
    params.not_before = ymd(today.yesterday().context("日付を数えられません")?);
    params.not_after = ymd(today.checked_add(jiff::Span::new().days(CERT_DAYS)).context("日付を数えられません")?);
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    let cert = params.self_signed(&key).context("証明書を作れません")?;
    let pem = format!("{}{}", cert.pem(), key.serialize_pem());
    write_private(path, pem.as_bytes())?;
    // 0.1.0 は証明書と鍵を別のファイルにしていた（もう使わない）
    for old in ["cert.pem", "key.pem"] {
        let _ = fs::remove_file(path.with_file_name(old));
    }
    let der =
        PrivateKeyDer::try_from(key.serialize_der()).map_err(|e| anyhow::anyhow!("証明書の鍵を使えません: {e}"))?;
    Ok((cert.der().clone(), der))
}

/// 鍵の入ったファイルを書く。隣に書いてから置き換える（途中で止まっても、壊れた組を残さない）。
/// Unix では、自分だけが読める 600（前のファイルの権限は引き継がない）。Windows は置き場の権限を継ぐ。
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("証明書の置き場がありません")?;
    fs::create_dir_all(dir).with_context(|| format!("{} を作れません", paths::show(dir)))?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o600));
    }
    let mut file = builder.tempfile_in(dir).with_context(|| format!("{} に書けません", paths::show(dir)))?;
    file.write_all(bytes).with_context(|| format!("{} を書けません", paths::show(path)))?;
    file.persist(path).with_context(|| format!("{} を書けません", paths::show(path)))?;
    Ok(())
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
            let cookie = Cookie::build((COOKIE, token))
                .http_only(true)
                .secure(true)
                .same_site(SameSite::Strict)
                .path("/")
                .max_age(SESSION_TTL.try_into().unwrap_or_default());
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
    let admitted = app.gate.as_ref().is_some_and(|g| g.admits(jar.get(COOKIE).map(Cookie::value), Instant::now()));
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
        assert!(!gate.admits(None, now));
        assert!(!gate.admits(Some("zz"), now));
        assert_eq!(gate.check(HOME, "abcd-efgh-jkmx", now), Check::Wrong);
        // 大文字・区切りは問わない
        let Check::Ok(token) = gate.check(HOME, " ABCD efgh JKMN ", now) else { panic!() };
        assert!(gate.admits(Some(&token), now));
        assert!(!gate.admits(Some(&hex::encode([0u8; 32])), now));
        // 長すぎる入力は比べない
        assert_eq!(gate.check(OTHER, &"a".repeat(MAX_TYPED + 1), now), Check::Wrong);
        // 時間が過ぎたら、ログインし直す
        assert!(gate.admits(Some(&token), now + SESSION_TTL - Duration::from_secs(1)));
        assert!(!gate.admits(Some(&token), now + SESSION_TTL));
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
        assert!(!gate.admits(Some(&first), now));
    }

    #[test]
    fn certificate_is_kept_while_it_covers_the_addresses() {
        let tmp = tempfile::tempdir().unwrap();
        let ip: IpAddr = "192.168.1.20".parse().unwrap();
        tls(tmp.path(), &[ip]).unwrap();
        let first = fs::read(tmp.path().join(CERT_DIR).join(CERT_FILE)).unwrap();
        let path = tmp.path().join(CERT_DIR).join(CERT_FILE);
        let (cert, _) = read_cert(&path).unwrap();
        assert!(covers(&cert, &["192.168.1.20".to_owned(), "localhost".to_owned()]));
        assert!(!covers(&cert, &["192.168.1.21".to_owned()]));
        // 同じ IP なら、同じ証明書のまま（ブラウザーの「進む」が続く）
        tls(tmp.path(), &[ip]).unwrap();
        assert_eq!(fs::read(tmp.path().join(CERT_DIR).join(CERT_FILE)).unwrap(), first);
        // IP が変わったら作り直す
        tls(tmp.path(), &["10.0.0.5".parse().unwrap()]).unwrap();
        assert_ne!(fs::read(tmp.path().join(CERT_DIR).join(CERT_FILE)).unwrap(), first);
        // 壊れていたら作り直す（起動できなくならない）
        fs::write(&path, "broken").unwrap();
        tls(tmp.path(), &[ip]).unwrap();
        assert!(read_cert(&path).is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "鍵はほかのユーザーが読めない");
        }
    }
}
