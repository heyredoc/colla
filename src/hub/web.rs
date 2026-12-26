//! 唯讀網頁。唯一能送出的動作是跟小動物互動，派工與核准只能在 TUI 進行。

use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::{Path as UrlPath, RawQuery, State as Ctx};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};
use tokio_stream::wrappers::{BroadcastStream, WatchStream};
use tokio_stream::{Stream, StreamExt};

use super::core::Core;
use super::{Ev, Machine, WebOptions};
use crate::lang::{self, later, speak, tlf, trf, Lang};
use crate::proto::{Poke, State, Usage};
use crate::{sprite, sys};

/// 一次性連結的有效秒數
const LINK_SECS: i64 = 300;
/// 登入後的有效秒數
const LOGIN_SECS: i64 = 30 * 86400;

/// hub 主迴圈用來更新網頁的把手。
pub struct Web {
    shared: Arc<Shared>,
    snap: watch::Sender<Arc<Snap>>,
    url: String,
}

#[derive(Default)]
struct Snap {
    full: Value,
    /// 辦公室螢幕用，不含人名與標題
    wall: Value,
    usage: HashMap<String, Usage>,
    members: Vec<String>,
}

#[derive(Clone)]
struct Poked {
    from: String,
    to: String,
    poke: Poke,
}

struct Shared {
    snap: watch::Receiver<Arc<Snap>>,
    pokes: broadcast::Sender<Poked>,
    /// 一次性連結的雜湊 → 成員與到期時間
    links: Mutex<HashMap<[u8; 32], (String, i64)>>,
    key: [u8; 32],
    hub: Sender<Ev>,
    wall: bool,
    secure: bool,
}

pub fn start(opt: &WebOptions, data: Option<&Path>, core: &Core, hub: Sender<Ev>) -> Result<Web> {
    // 登入用的金鑰存在資料庫，hub 重新啟動後不必重新登入
    let key = match core.setting("web_key")? {
        Some(k) => {
            let mut b = [0; 32];
            for (i, x) in b.iter_mut().enumerate() {
                *x = u8::from_str_radix(k.get(i * 2..i * 2 + 2).unwrap_or("00"), 16)?;
            }
            b
        }
        None => {
            let b = sys::random::<32>();
            core.set_setting("web_key", &sys::hex(&b))?;
            b
        }
    };
    // 只聽本機時可以不加密，例如放在公司的反向代理後面
    let secure = opt.cert.is_some() || !opt.listen.ip().is_loopback();
    let tls = if secure { Some(certificate(opt, data)?) } else { None };

    let listener = TcpListener::bind(opt.listen).with_context(|| tlf!("無法使用 {}", opt.listen))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let scheme = if secure { "https" } else { "http" };
    let host = if opt.listen.ip().is_loopback() { opt.listen.ip().to_string() } else { sys::hostname() };
    let url = opt.url.clone().unwrap_or_else(|| format!("{scheme}://{host}:{port}"));

    let (snap, seen) = watch::channel(Arc::new(Snap::default()));
    let shared = Arc::new(Shared {
        snap: seen,
        pokes: broadcast::channel(64).0,
        links: Mutex::new(HashMap::new()),
        key,
        hub,
        wall: opt.wall,
        secure,
    });
    let app = routes(shared.clone());
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    std::thread::spawn(move || {
        let served = rt.block_on(async move {
            match tls {
                Some((cert, key)) => {
                    // ring 只需要 C 編譯器就能建置；aws-lc 還需要 cmake
                    #[allow(deprecated)]
                    let _ = rustls::crypto::ring::default_provider().install_default();
                    let conf = axum_server::tls_rustls::RustlsConfig::from_pem(cert, key).await?;
                    axum_server::from_tcp_rustls(listener, conf)?.serve(app.into_make_service()).await
                }
                None => axum_server::from_tcp(listener)?.serve(app.into_make_service()).await,
            }
        });
        if let Err(e) = served {
            eprintln!("{}", trf!("網頁停止：{}", e));
        }
    });
    eprintln!("{}", trf!("網頁：{}", url));
    Ok(Web { shared, snap, url: url.trim_end_matches('/').into() })
}

/// 使用指定的憑證，沒有就產生自簽憑證並留著下次使用。
fn certificate(opt: &WebOptions, data: Option<&Path>) -> Result<(Vec<u8>, Vec<u8>)> {
    if let (Some(c), Some(k)) = (&opt.cert, &opt.key) {
        let read = |p: &Path| fs::read(p).with_context(|| tlf!("讀不到 {}", p.display()));
        return Ok((read(c)?, read(k)?));
    }
    let files = data.map(|d| (d.join("web-cert.pem"), d.join("web-key.pem")));
    if let Some((c, k)) = &files {
        if let (Ok(c), Ok(k)) = (fs::read(c), fs::read(k)) {
            return Ok((c, k));
        }
    }
    let made = rcgen::generate_simple_self_signed(vec![sys::hostname(), "localhost".into()])?;
    let (cert, key) = (made.cert.pem().into_bytes(), made.signing_key.serialize_pem().into_bytes());
    if let Some((c, k)) = &files {
        sys::write_atomic(c, &cert)?;
        sys::write_atomic(k, &key)?;
        eprintln!("{}", trf!("已產生自簽憑證 {}，瀏覽器第一次會跳出警告", c.display()));
    }
    Ok((cert, key))
}

impl Web {
    /// 產生只能用一次的登入連結。
    pub fn link(&self, who: &str) -> String {
        let token = sys::hex(&sys::random::<24>());
        let now = sys::now();
        let mut links = self.shared.links.lock().expect("不會在持有鎖時中斷");
        links.retain(|_, (_, until)| *until > now);
        links.insert(Sha256::digest(token.as_bytes()).into(), (who.into(), now + LINK_SECS));
        format!("{}/in/{token}", self.url)
    }

    pub fn poke(&self, from: &str, to: &str, poke: Poke) {
        let _ = self.shared.pokes.send(Poked { from: from.into(), to: to.into(), poke });
    }

    pub fn publish(&self, s: &State, usage: HashMap<String, Usage>, m: &Machine, running: usize, slots: usize) {
        let machine = json!({
            "cpu": m.cpu, "mem": m.mem.0, "mem_total": m.mem.1, "running": running, "slots": slots,
        });
        self.snap.send_replace(Arc::new(Snap {
            full: page_state(s, &machine),
            wall: wall_state(s, &machine),
            usage,
            members: s.members.iter().map(|m| m.name.clone()).collect(),
        }));
    }
}

fn page_state(s: &State, machine: &Value) -> Value {
    let hour = sys::hour();
    let members: Vec<Value> = s
        .members
        .iter()
        .map(|m| {
            let mut v = json!(m);
            v["id"] = json!(m.name);
            v["donate"]["open"] = json!(m.donate.open_at(hour));
            v
        })
        .collect();
    json!({ "dept": s.dept, "members": members, "jobs": s.jobs, "machine": machine, "team": s.team_usage })
}

/// 公開在辦公室的螢幕上，所以只留下動物、狀態與件數。
fn wall_state(s: &State, machine: &Value) -> Value {
    let id = |name: &str| s.members.iter().position(|m| m.name == name).map(|i| format!("m{i}"));
    let members: Vec<Value> = s
        .members
        .iter()
        .enumerate()
        .map(|(i, m)| {
            json!({
                "id": format!("m{i}"), "online": m.online, "mood": m.mood,
                "pet": { "species": m.pet.species, "name": "", "scarf": m.pet.scarf },
            })
        })
        .collect();
    let jobs: Vec<Value> = s
        .jobs
        .iter()
        .map(|j| {
            json!({
                "id": j.id, "stage": j.stage, "label": j.label, "mode": j.mode,
                "from": id(&j.from), "by": j.by.as_deref().and_then(id),
            })
        })
        .collect();
    json!({ "dept": s.dept, "members": members, "jobs": jobs, "machine": machine, "wall": true })
}

// ------------------------------------------------------------------ 登入

fn hmac(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let pad = |x: u8| {
        let mut block = [x; 64];
        block.iter_mut().zip(key).for_each(|(b, k)| *b ^= k);
        block
    };
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(msg).finalize();
    Sha256::new().chain_update(pad(0x5c)).chain_update(inner).finalize().into()
}

/// 不論內容是否相同，花費的時間都一樣。
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn sign(key: &[u8; 32], who: &str, until: i64) -> String {
    let body = format!("{}.{until}", sys::hex(who.as_bytes()));
    let mac = sys::hex(&hmac(key, body.as_bytes()));
    format!("{body}.{mac}")
}

fn verify(key: &[u8; 32], cookie: &str, now: i64) -> Option<String> {
    let (body, mac) = cookie.rsplit_once('.')?;
    if !same(mac.as_bytes(), sys::hex(&hmac(key, body.as_bytes())).as_bytes()) {
        return None;
    }
    let (who, until) = body.split_once('.')?;
    if until.parse::<i64>().ok()? < now {
        return None;
    }
    let bytes = (0..who.len()).step_by(2).map(|i| u8::from_str_radix(who.get(i..i + 2)?, 16).ok());
    String::from_utf8(bytes.collect::<Option<Vec<u8>>>()?).ok()
}

impl Shared {
    fn who(&self, h: &HeaderMap) -> Option<String> {
        let who = cookie(h, "colla").find_map(|c| verify(&self.key, c, sys::now()))?;
        // 已移除的成員立刻失效
        self.snap.borrow().members.contains(&who).then_some(who)
    }
}

// ------------------------------------------------------------------ 路由

type App = Ctx<Arc<Shared>>;

fn routes(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/", get(board))
        .route("/wall", get(wall))
        .route("/in/{token}", get(enter))
        .route("/events", get(events))
        .route("/wall/events", get(wall_events))
        .route("/poke", post(poke))
        .route("/app.js", get(|| async { asset("text/javascript; charset=utf-8", include_str!("../../web/app.js")) }))
        .route("/look.js", get(|| async { asset("text/javascript; charset=utf-8", include_str!("../../web/look.js")) }))
        .route("/app.css", get(|| async { asset("text/css; charset=utf-8", include_str!("../../web/app.css")) }))
        .route("/font.woff2", get(|| async { asset("font/woff2", &include_bytes!("../../web/font.woff2")[..]) }))
        .route("/sprites.json", get(|| async { asset("application/json", sprite::json()) }))
        .route("/lang/{code}", get(|UrlPath(code): UrlPath<String>| async move { words(&code) }))
        .layer(axum::middleware::map_response(harden))
        .with_state(shared)
}

/// 每個回應都加上的安全標頭。頁面不使用任何外部資源與行內程式。
async fn harden(mut r: Response) -> Response {
    const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
        img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    let h = r.headers_mut();
    for (k, v) in
        [("content-security-policy", CSP), ("x-content-type-options", "nosniff"), ("referrer-policy", "no-referrer")]
    {
        h.insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    h.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    r
}

fn asset(kind: &'static str, body: impl IntoResponse) -> Response {
    let head = [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-cache")];
    (head, body).into_response()
}

/// 整份翻譯。頁面收到的訊息可能包含任何一句，所以不挑。
fn words(code: &str) -> Response {
    let l = code.strip_suffix(".json").and_then(Lang::parse).unwrap_or_default();
    asset("application/json", serde_json::to_string(&l.words()).unwrap_or_default())
}

fn html(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

const PAGE: &str = include_str!("../../web/index.html");
const LOGIN: &str = include_str!("../../web/login.html");

fn cookie<'a>(h: &'a HeaderMap, name: &str) -> impl Iterator<Item = &'a str> + use<'a> {
    let name = format!("{name}=");
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(move |kv| kv.trim().strip_prefix(name.as_str()))
}

/// 網址裡的設定，例如 `/wall?lang=en&theme=green`。掛在牆上的螢幕沒有人會去點。
fn asked<'a>(q: &'a RawQuery, name: &str) -> Option<&'a str> {
    q.0.as_deref()?.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v))
}

/// 依序是網址、在頁面上選過的、瀏覽器的設定。
fn lang_of(h: &HeaderMap, q: &RawQuery) -> Lang {
    let browser = h.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let all = asked(q, "lang").into_iter().chain(cookie(h, "colla_lang")).chain(browser.split([',', ';']));
    all.into_iter().find_map(Lang::parse).unwrap_or_else(lang::now)
}

/// 配色只認得這幾種，其他的交給頁面自己決定。
fn theme_of(h: &HeaderMap, q: &RawQuery) -> &'static str {
    const ALL: [&str; 5] = ["dark", "light", "green", "blue", "gray"];
    let mut said = asked(q, "theme").into_iter().chain(cookie(h, "colla_theme"));
    said.find_map(|s| ALL.iter().find(|t| **t == s).copied()).unwrap_or("")
}

/// 把 `{{文字}}` 換成那個人的語言，並記下他選的配色。
fn page(h: &HeaderMap, q: &RawQuery, text: &str, why: &str) -> String {
    let l = lang_of(h, q);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("{{") {
        let (key, after) = after.split_once("}}").unwrap_or((after, ""));
        out += before;
        match key {
            "lang" => out += l.code(),
            "theme" => out += theme_of(h, q),
            "why" => out += &speak(l, why, &[]),
            _ => out += &speak(l, key, &[]),
        }
        rest = after;
    }
    out + rest
}

async fn board(Ctx(s): App, h: HeaderMap, q: RawQuery) -> Response {
    match s.who(&h) {
        Some(_) => html(StatusCode::OK, page(&h, &q, PAGE, "")),
        None => html(StatusCode::UNAUTHORIZED, page(&h, &q, LOGIN, later!("這個頁面只給部門成員看。"))),
    }
}

async fn wall(Ctx(s): App, h: HeaderMap, q: RawQuery) -> Response {
    if s.wall {
        html(StatusCode::OK, page(&h, &q, &PAGE.replace("data-page=\"board\"", "data-page=\"wall\""), ""))
    } else {
        html(StatusCode::NOT_FOUND, page(&h, &q, LOGIN, later!("這個 hub 沒有開放辦公室螢幕頁。")))
    }
}

async fn enter(Ctx(s): App, h: HeaderMap, q: RawQuery, UrlPath(token): UrlPath<String>) -> Response {
    let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let found = s.links.lock().expect("不會在持有鎖時中斷").remove(&hash);
    match found {
        Some((who, until)) if until > sys::now() => {
            let value = sign(&s.key, &who, sys::now() + LOGIN_SECS);
            let secure = if s.secure { "; Secure" } else { "" };
            let cookie = format!("colla={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={LOGIN_SECS}{secure}");
            let head = [(header::SET_COOKIE, cookie), (header::LOCATION, "/".into())];
            (StatusCode::SEE_OTHER, head).into_response()
        }
        _ => html(StatusCode::GONE, page(&h, &q, LOGIN, later!("這個連結已經用過或過期了。"))),
    }
}

fn stream(s: &Shared, who: Option<String>) -> Sse<impl Stream<Item = Result<Event, Infallible>> + use<>> {
    let wall = who.is_none();
    let viewer = who.clone();
    let states = WatchStream::new(s.snap.clone()).map(move |snap| {
        let mut v = if wall { snap.wall.clone() } else { snap.full.clone() };
        if let (Some(w), Some(o)) = (&viewer, v.as_object_mut()) {
            o.insert("me".into(), json!(w));
            o.insert("usage".into(), json!(snap.usage.get(w)));
        }
        if let Some(o) = v.as_object_mut() {
            o.insert("now".into(), json!(sys::now()));
        }
        Event::default().event("state").data(v.to_string())
    });
    let seen = s.snap.clone();
    let pokes = BroadcastStream::new(s.pokes.subscribe()).filter_map(move |p| {
        let p = p.ok()?;
        let to = if wall {
            let i = seen.borrow().members.iter().position(|m| *m == p.to)?;
            json!({ "to": format!("m{i}"), "poke": p.poke })
        } else {
            json!({ "from": p.from, "to": p.to, "poke": p.poke })
        };
        Some(Event::default().event("poke").data(to.to_string()))
    });
    Sse::new(states.merge(pokes).map(Ok)).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

async fn events(Ctx(s): App, h: HeaderMap) -> Response {
    match s.who(&h) {
        Some(who) => stream(&s, Some(who)).into_response(),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn wall_events(Ctx(s): App) -> Response {
    if s.wall {
        stream(&s, None).into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[derive(Deserialize)]
struct PokeForm {
    to: String,
    poke: Poke,
}

/// 其他網站無法偽造這個請求：自訂標頭會先觸發跨站檢查，而這裡從不允許跨站。
async fn poke(Ctx(s): App, h: HeaderMap, Json(f): Json<PokeForm>) -> StatusCode {
    let Some(from) = s.who(&h) else { return StatusCode::UNAUTHORIZED };
    if h.get("x-colla").is_none() {
        return StatusCode::FORBIDDEN;
    }
    let _ = s.hub.send(Ev::WebPoke { from, to: f.to, poke: f.poke });
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_a_known_vector() {
        // Python: hmac.new(b"k"*32, b"hello", "sha256").hexdigest()
        let mac = sys::hex(&hmac(&[b'k'; 32], b"hello"));
        assert_eq!(mac, "b77dedb81d7deb352f617552af07a682c4267366ef53870025bc48b701c8a76d");
    }

    #[test]
    fn cookies_cannot_be_changed() {
        let key = [7; 32];
        let c = sign(&key, "艾咪", 1000);
        assert_eq!(verify(&key, &c, 999).as_deref(), Some("艾咪"));
        assert_eq!(verify(&key, &c, 1001), None, "過期");
        assert_eq!(verify(&[8; 32], &c, 999), None, "金鑰不同");
        let (body, mac) = c.rsplit_once('.').unwrap();
        let longer = body.replace(".1000", ".9999");
        assert_eq!(verify(&key, &format!("{longer}.{mac}"), 999), None, "竄改期限");
        assert_eq!(verify(&key, "x", 0), None);
    }

    #[test]
    fn wall_never_shows_names_or_titles() {
        let s: State = serde_json::from_value(json!({
            "dept": "韌體部",
            "members": [{
                "name": "louis", "online": true, "mood": "work", "doing": "修 boot rom", "pats": 0, "skills": [],
                "pet": { "species": "blackbear", "name": "阿黑", "scarf": 1 },
                "donate": { "on": true, "per_week": 5, "from": 0, "to": 0, "left": 5 },
            }],
            "jobs": [{
                "id": 1, "channel": "大廳", "title": "祕密專案", "from": "louis", "to": null, "by": "louis",
                "repo": "secret", "mode": "ask", "skills": ["k"], "stage": "running", "label": "none", "note": "x",
                "after": null, "created": 0, "started": null, "ended": null,
            }],
            "channels": [], "repos": [], "usage": null, "team_usage": null,
        }))
        .unwrap();
        let text = wall_state(&s, &json!({})).to_string();
        for hidden in ["louis", "祕密", "secret", "阿黑", "boot"] {
            assert!(!text.contains(hidden), "{hidden} 不該出現：{text}");
        }
    }
}
