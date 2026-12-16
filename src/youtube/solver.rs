//! In-process QuickJS/EJS challenge solver for YouTube stream URLs.
//!
//! YouTube scrambles the `n` throttling parameter and `signatureCipher` values
//! using its player script. The public-domain yt-dlp EJS solver scripts are
//! embedded in the binary and run inside statically linked QuickJS (`rquickjs`),
//! so no Deno, Node, yt-dlp, or external runtime is required. Player scripts and
//! solver scripts are cached and refreshed automatically with embedded fallbacks.

use super::components;
use anyhow::{Context, Result, anyhow, bail};
use rquickjs::{Context as QjsContext, Function, Object, Runtime};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
const PLAYER_TTL: Duration = Duration::from_secs(3600);
const FAILURE_TTL: Duration = Duration::from_secs(600);
const IDLE: Duration = Duration::from_secs(20);
const JS_LIMIT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct PlayerInfo {
    pub id: String,
    pub sts: u32,
}

type SolveReply = oneshot::Sender<Result<(Option<String>, Option<String>)>>;

enum Job {
    Preprocess {
        base_js: String,
        lib: String,
        core: String,
        reply: oneshot::Sender<Result<String>>,
    },
    Solve {
        path: PathBuf,
        n: Option<String>,
        sig: Option<String>,
        reply: SolveReply,
    },
}

pub struct Solver {
    dir: PathBuf,
    worker: Mutex<Option<std::sync::mpsc::Sender<Job>>>,
    player_cache: AsyncMutex<Option<(PlayerInfo, Instant)>>,
    failed_until: Mutex<Option<Instant>>,
}

pub fn global() -> &'static Solver {
    static SOLVER: OnceLock<Solver> = OnceLock::new();
    SOLVER.get_or_init(|| Solver::new(components::components_dir().join("players")))
}

type SlotCache = Mutex<HashMap<(String, bool, String), String>>;

fn slot_cache() -> &'static SlotCache {
    static CACHE: OnceLock<SlotCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

impl Solver {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            worker: Mutex::new(None),
            player_cache: AsyncMutex::new(None),
            failed_until: Mutex::new(None),
        }
    }

    /// The current player version and signatureTimestamp, downloading and
    /// preprocessing the player script once per version (cached on disk).
    pub async fn player(&self, http: &reqwest::Client) -> Result<PlayerInfo> {
        let mut cached = self.player_cache.lock().await;
        if let Some((info, at)) = cached.as_ref()
            && at.elapsed() < PLAYER_TTL
        {
            return Ok(info.clone());
        }
        if let Ok(guard) = self.failed_until.lock()
            && guard.is_some_and(|until| Instant::now() < until)
        {
            bail!("challenge solver player preparation failed recently");
        }
        match self.prepare(http).await {
            Ok(info) => {
                *cached = Some((info.clone(), Instant::now()));
                if let Ok(mut guard) = self.failed_until.lock() {
                    *guard = None;
                }
                Ok(info)
            }
            Err(err) => {
                if let Ok(mut guard) = self.failed_until.lock() {
                    *guard = Some(Instant::now() + FAILURE_TTL);
                }
                Err(err)
            }
        }
    }

    async fn prepare(&self, http: &reqwest::Client) -> Result<PlayerInfo> {
        let iframe = http
            .get("https://www.youtube.com/iframe_api")
            .header("User-Agent", BROWSER_UA)
            .send()
            .await
            .context("fetch youtube iframe_api")?
            .error_for_status()
            .context("youtube iframe_api HTTP")?
            .text()
            .await?;
        let id = parse_player_id(&iframe)
            .ok_or_else(|| anyhow!("no player id found in youtube iframe_api"))?;
        let script_path = self.dir.join(format!("{id}.js"));
        let sts_path = self.dir.join(format!("{id}.sts"));
        if script_path.is_file()
            && let Ok(sts_text) = std::fs::read_to_string(&sts_path)
            && let Ok(sts) = sts_text.trim().parse::<u32>()
            && std::fs::metadata(&script_path)
                .map(|m| m.len() > 100)
                .unwrap_or(false)
        {
            return Ok(PlayerInfo { id, sts });
        }
        let base_urls = [
            format!("https://www.youtube.com/s/player/{id}/player_ias.vflset/en_US/base.js"),
            format!("https://www.youtube.com/s/player/{id}/tv-player-ias.vflset/tv-player-ias.js"),
        ];
        let mut base = None;
        let mut last_err = None;
        for url in &base_urls {
            match http.get(url).header("User-Agent", BROWSER_UA).send().await {
                Ok(resp) => match resp.error_for_status() {
                    Ok(ok) => match ok.text().await {
                        Ok(text) if text.len() > 1000 => {
                            base = Some(text);
                            break;
                        }
                        Ok(_) => {
                            last_err = Some(format!("{url}: unexpectedly short player script"))
                        }
                        Err(e) => last_err = Some(format!("{url}: {e}")),
                    },
                    Err(e) => last_err = Some(format!("{url}: {e}")),
                },
                Err(e) => last_err = Some(format!("{url}: {e}")),
            }
        }
        let base = base.ok_or_else(|| {
            anyhow!(
                "could not download player script {id}: {}",
                last_err.unwrap_or_else(|| "unknown error".into())
            )
        })?;
        let sts = parse_signature_timestamp(&base)
            .ok_or_else(|| anyhow!("no signatureTimestamp in player script {id}"))?;
        let (lib, core) = components::solver_scripts();
        let (reply, rx) = oneshot::channel();
        self.send(Job::Preprocess {
            base_js: base,
            lib,
            core,
            reply,
        })?;
        let pre = rx
            .await
            .context("solver worker stopped before preprocessing player")?
            .with_context(|| format!("preparing player {id}"))?;
        std::fs::create_dir_all(&self.dir)?;
        let tmp = script_path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, pre.as_bytes())?;
        std::fs::rename(&tmp, &script_path)?;
        std::fs::write(&sts_path, sts.to_string())?;
        // Keep only the current player version (~4 MB preprocessed).
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            let keep_js = format!("{id}.js");
            let keep_sts = format!("{id}.sts");
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name != keep_js && name != keep_sts {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Ok(PlayerInfo { id, sts })
    }

    fn send(&self, mut job: Job) -> Result<()> {
        let mut worker = self
            .worker
            .lock()
            .map_err(|_| anyhow!("solver worker lock poisoned"))?;
        if let Some(tx) = worker.as_ref() {
            match tx.send(job) {
                Ok(()) => return Ok(()),
                Err(err) => job = err.0,
            }
        }
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("dlyt-jsc-worker".into())
            .stack_size(64 << 20)
            .spawn(move || worker_loop(rx))
            .context("spawn solver worker")?;
        tx.send(job)
            .map_err(|_| anyhow!("solver worker failed to start"))?;
        *worker = Some(tx);
        Ok(())
    }

    /// Solve an `n` challenge and/or signature challenge for one player.
    pub async fn solve(
        &self,
        player: &PlayerInfo,
        n: Option<&str>,
        sig: Option<&str>,
    ) -> Result<(Option<String>, Option<String>)> {
        let mut out_n = None;
        let mut out_sig = None;
        let mut todo_n = None;
        let mut todo_sig = None;
        {
            let cache = slot_cache().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(challenge) = n {
                match cache.get(&(player.id.clone(), false, challenge.to_string())) {
                    Some(solved) => out_n = Some(solved.clone()),
                    None => todo_n = Some(challenge.to_string()),
                }
            }
            if let Some(challenge) = sig {
                match cache.get(&(player.id.clone(), true, challenge.to_string())) {
                    Some(solved) => out_sig = Some(solved.clone()),
                    None => todo_sig = Some(challenge.to_string()),
                }
            }
        }
        if todo_n.is_none() && todo_sig.is_none() {
            return Ok((out_n, out_sig));
        }
        let path = self.dir.join(format!("{}.js", player.id));
        let (reply_tx, reply_rx) = oneshot::channel();
        self.send(Job::Solve {
            path: path.clone(),
            n: todo_n.clone(),
            sig: todo_sig.clone(),
            reply: reply_tx,
        })?;
        let result = match reply_rx.await {
            Ok(result) => result,
            Err(_) => {
                // The worker exited after its idle timeout between queueing and
                // picking the job up; spawn a fresh one and retry once.
                let (reply_tx, reply_rx) = oneshot::channel();
                self.send(Job::Solve {
                    path,
                    n: todo_n.clone(),
                    sig: todo_sig.clone(),
                    reply: reply_tx,
                })?;
                reply_rx.await.context("solver worker stopped")?
            }
        };
        let (solved_n, solved_sig) =
            result.with_context(|| format!("solving challenges for player {}", player.id))?;
        if let (Some(challenge), Some(solved)) = (todo_n.as_ref(), solved_n.as_ref()) {
            let mut cache = slot_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(
                (player.id.clone(), false, challenge.clone()),
                solved.clone(),
            );
            out_n = Some(solved.clone());
        }
        if let (Some(challenge), Some(solved)) = (todo_sig.as_ref(), solved_sig.as_ref()) {
            let mut cache = slot_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache.insert((player.id.clone(), true, challenge.clone()), solved.clone());
            out_sig = Some(solved.clone());
        }
        Ok((out_n, out_sig))
    }
}

fn worker_loop(rx: std::sync::mpsc::Receiver<Job>) {
    let mut loaded: Option<(PathBuf, Runtime, QjsContext)> = None;
    loop {
        match rx.recv_timeout(IDLE) {
            Ok(Job::Preprocess {
                base_js,
                lib,
                core,
                reply,
            }) => {
                let _ = reply.send(preprocess(&base_js, &lib, &core));
            }
            Ok(Job::Solve {
                path,
                n,
                sig,
                reply,
            }) => {
                let needs_load = loaded.as_ref().is_none_or(|(p, _, _)| p != &path);
                if needs_load {
                    loaded = None;
                    match load_player(&path) {
                        Ok((rt, ctx)) => loaded = Some((path.clone(), rt, ctx)),
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            continue;
                        }
                    }
                }
                let Some((_, rt, ctx)) = loaded.as_ref() else {
                    let _ = reply.send(Err(anyhow!("solver runtime not loaded")));
                    continue;
                };
                let result = solve_with_runtime(rt, ctx, n.as_deref(), sig.as_deref());
                let _ = reply.send(result);
            }
            Err(_) => return,
        }
    }
}

fn new_runtime(limit: Duration) -> Result<Runtime> {
    let rt = Runtime::new().map_err(|e| anyhow!("QuickJS runtime: {e}"))?;
    rt.set_max_stack_size(64 << 20);
    let deadline = Instant::now() + limit;
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    Ok(rt)
}

fn js_error(ctx: &rquickjs::Ctx<'_>, err: rquickjs::Error) -> anyhow::Error {
    if matches!(err, rquickjs::Error::Exception) {
        let caught = ctx.catch();
        let msg = caught
            .as_exception()
            .map(|e| e.to_string())
            .or_else(|| caught.as_string().and_then(|s| s.to_string().ok()));
        anyhow!("js exception: {}", msg.unwrap_or_else(|| "unknown".into()))
    } else {
        anyhow!("js error: {err}")
    }
}

/// Run a small JavaScript program with a captured `console.log`, used to
/// smoke-test solver scripts before accepting an updated download.
fn run_program_thread(program: String, limit: Duration) -> Result<String> {
    let handle = std::thread::Builder::new()
        .name("dlyt-jsc-check".into())
        .stack_size(64 << 20)
        .spawn(move || -> Result<String> {
            let rt = new_runtime(limit)?;
            let ctx = QjsContext::full(&rt).map_err(|e| anyhow!("QuickJS context: {e}"))?;
            ctx.with(|ctx| {
                let logged = Rc::new(RefCell::new(String::new()));
                let console =
                    Object::new(ctx.clone()).map_err(|e| anyhow!("QuickJS console object: {e}"))?;
                let sink = logged.clone();
                console
                    .set(
                        "log",
                        Function::new(ctx.clone(), move |line: String| {
                            let mut s = sink.borrow_mut();
                            s.push_str(&line);
                            s.push('\n');
                        })
                        .map_err(|e| anyhow!("QuickJS console.log: {e}"))?,
                    )
                    .map_err(|e| anyhow!("QuickJS console set: {e}"))?;
                ctx.globals()
                    .set("console", console)
                    .map_err(|e| anyhow!("QuickJS globals: {e}"))?;
                ctx.eval::<(), _>(program.as_bytes())
                    .map_err(|e| js_error(&ctx, e))?;
                let out = logged.borrow().clone();
                Ok(out)
            })
        })
        .context("spawn QuickJS check thread")?;
    handle
        .join()
        .map_err(|_| anyhow!("QuickJS check thread panicked"))?
}

/// CommonJS-style `require` shim for newer EJS builds (which load meriyah and
/// astring as modules) plus globals for older bundled builds.
const EJS_DEPS_GLUE: &str = r#"
var __ejsDeps = (typeof lib !== "undefined" && lib) ? ((lib.meriyah && lib.astring) ? lib : ((lib.lib && lib.lib.meriyah && lib.lib.astring) ? lib.lib : null)) : null;
if (__ejsDeps) { globalThis.meriyah = __ejsDeps.meriyah; globalThis.astring = __ejsDeps.astring; }
if (typeof globalThis.require === "undefined") {
  globalThis.require = function(name) {
    if (__ejsDeps) {
      if (name === "meriyah") return __ejsDeps.meriyah;
      if (name === "astring") return __ejsDeps.astring;
    }
    throw new Error("Unsupported module: " + name);
  };
}
if (typeof globalThis.structuredClone === "undefined") {
  globalThis.structuredClone = function cloneValue(value) {
    if (value === null || typeof value !== "object") return value;
    if (value instanceof Date) return new Date(value.getTime());
    if (value instanceof RegExp) return new RegExp(value.source, value.flags);
    if (Array.isArray(value)) return value.map(cloneValue);
    var out = {};
    for (var key in value) {
      if (Object.prototype.hasOwnProperty.call(value, key)) out[key] = cloneValue(value[key]);
    }
    return out;
  };
}
"#;

const EJS_JSC_ALIAS: &str = r#"
var __dlytJsc = (typeof jsc === "function") ? jsc : (jsc && typeof jsc.default === "function" ? jsc.default : jsc);
"#;

pub fn validate_solver_scripts(lib: &str, core: &str) -> Result<()> {
    let program = format!(
        "{lib}\n{EJS_DEPS_GLUE}\n{core}\n{EJS_JSC_ALIAS}\nconsole.log(typeof __dlytJsc);\n"
    );
    let out = run_program_thread(program, Duration::from_secs(20))?;
    if out.trim() != "function" {
        bail!("EJS solver scripts did not define a jsc() function");
    }
    Ok(())
}

fn preprocess(base: &str, lib: &str, core: &str) -> Result<String> {
    let rt = new_runtime(Duration::from_secs(60))?;
    let ctx = QjsContext::full(&rt).map_err(|e| anyhow!("QuickJS context: {e}"))?;
    ctx.with(|ctx| {
        let input =
            json!({"type": "player", "player": base, "output_preprocessed": true, "requests": []});
        let src = format!(
            "{lib}\n{EJS_DEPS_GLUE}\n{core}\n{EJS_JSC_ALIAS}\nJSON.stringify(__dlytJsc({input}))"
        );
        let out: String = ctx.eval(src.as_bytes()).map_err(|e| js_error(&ctx, e))?;
        let value: Value = serde_json::from_str(&out).context("decode solver output")?;
        value
            .get("preprocessed_player")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                anyhow!(
                    "solver returned no preprocessed player: {}",
                    out.chars().take(200).collect::<String>()
                )
            })
    })
}

fn load_player(path: &Path) -> Result<(Runtime, QjsContext)> {
    let pre = std::fs::read_to_string(path)
        .with_context(|| format!("read preprocessed player {}", path.display()))?;
    let rt = new_runtime(Duration::from_secs(60))?;
    let ctx = QjsContext::full(&rt).map_err(|e| anyhow!("QuickJS context: {e}"))?;
    let src =
        format!("var _r = {{n: null, sig: null}};\n(function (_result) {{\n{pre}\n}})(_r);\n");
    ctx.with(|ctx| {
        ctx.eval::<(), _>(src.as_bytes())
            .map_err(|e| js_error(&ctx, e))
    })?;
    Ok((rt, ctx))
}

fn solve_with_runtime(
    rt: &Runtime,
    ctx: &QjsContext,
    n: Option<&str>,
    sig: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    let deadline = Instant::now() + JS_LIMIT;
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    ctx.with(|ctx| {
        let run = |kind: &str, input: Option<&str>| -> Result<Option<String>> {
            let Some(input) = input else {
                return Ok(None);
            };
            let src = format!("_r.{kind}({})", serde_json::to_string(input)?);
            let out: String = ctx.eval(src.as_bytes()).map_err(|e| js_error(&ctx, e))?;
            Ok(Some(out))
        };
        Ok((run("n", n)?, run("sig", sig)?))
    })
}

/// `player/<8 hex>/` (slashes may be JSON-escaped in iframe_api).
pub fn parse_player_id(text: &str) -> Option<String> {
    for (idx, _) in text.match_indices("player") {
        let rest = &text[idx + "player".len()..];
        let rest = rest.trim_start_matches(['\\', '/']);
        if rest.len() < 10 {
            continue;
        }
        let id = &rest[..8];
        let next = &rest[8..];
        if id.bytes().all(|b| b.is_ascii_hexdigit())
            && (next.starts_with('/') || next.starts_with('\\'))
        {
            return Some(id.to_string());
        }
    }
    None
}

/// `signatureTimestamp:20732` (or `sts:20732`, occasionally `=`) in player JS.
pub fn parse_signature_timestamp(js: &str) -> Option<u32> {
    for key in ["signatureTimestamp", "sts"] {
        for (idx, _) in js.match_indices(key) {
            let rest = js[idx + key.len()..].trim_start();
            let Some(rest) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')) else {
                continue;
            };
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if (4..=6).contains(&digits.len())
                && let Ok(value) = digits.parse::<u32>()
            {
                return Some(value);
            }
        }
    }
    None
}

pub fn query_param(raw_url: &str, key: &str) -> Option<String> {
    let url = url::Url::parse(raw_url).ok()?;
    url.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

/// Rebuild a stream URL with the solved `n` parameter and signature.
pub fn finalize_stream_url(
    raw_url: &str,
    sp: Option<&str>,
    sig: Option<&str>,
    n_solved: Option<&str>,
) -> Result<String> {
    let mut url =
        url::Url::parse(raw_url).with_context(|| format!("parse stream url {raw_url}"))?;
    let mut pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    if let Some(n) = n_solved {
        let mut replaced = false;
        for (k, v) in pairs.iter_mut() {
            if k == "n" {
                *v = n.to_string();
                replaced = true;
            }
        }
        if !replaced {
            pairs.push(("n".into(), n.to_string()));
        }
    }
    if let (Some(sp), Some(sig)) = (sp, sig) {
        pairs.retain(|(k, _)| k != sp);
        pairs.push((sp.to_string(), sig.to_string()));
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_player_id_and_signature_timestamp() {
        let api = r"var a='https:\/\/www.youtube.com\/s\/player\/5203c085\/www-widgetapi.vflset';";
        assert_eq!(parse_player_id(api).as_deref(), Some("5203c085"));
        assert_eq!(
            parse_player_id("https://www.youtube.com/s/player/0123abcd/base.js").as_deref(),
            Some("0123abcd")
        );
        assert_eq!(parse_player_id("nothing here"), None);
        assert_eq!(
            parse_signature_timestamp("x={a:1,signatureTimestamp:20732,b:2}"),
            Some(20732)
        );
        assert_eq!(
            parse_signature_timestamp("signatureTimestamp=20780&x"),
            Some(20780)
        );
        assert_eq!(parse_signature_timestamp("sts:20412,more"), Some(20412));
        assert_eq!(parse_signature_timestamp("no sts"), None);
    }

    #[test]
    fn finalizes_stream_url_with_n_and_signature() {
        let raw = "https://rr1.googlevideo.com/videoplayback?itag=140&n=abc&other=1";
        let out = finalize_stream_url(raw, Some("sig"), Some("SIGVALUE"), Some("NEWN")).unwrap();
        let parsed = url::Url::parse(&out).unwrap();
        let pairs: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(pairs.get("n").map(String::as_str), Some("NEWN"));
        assert_eq!(pairs.get("sig").map(String::as_str), Some("SIGVALUE"));
        assert_eq!(pairs.get("other").map(String::as_str), Some("1"));
    }

    #[tokio::test]
    #[ignore = "live network: fetches the current YouTube player and solves sample challenges"]
    async fn live_solver_prepares_player_and_solves() {
        let http = reqwest::Client::builder()
            .user_agent(BROWSER_UA)
            .timeout(Duration::from_secs(25))
            .build()
            .unwrap();
        let info = global().player(&http).await.unwrap();
        println!("player={} sts={}", info.id, info.sts);
        let (n, sig) = global()
            .solve(&info, Some("abc"), Some("abcdefghij"))
            .await
            .unwrap();
        println!("n={n:?} sig={sig:?}");
        assert!(n.is_some());
        assert!(sig.is_some());
    }

    #[test]
    fn quickjs_runs_and_embedded_solver_scripts_validate() {
        let out = run_program_thread(
            "var a = [3, 1, 2]; a.sort(); console.log(JSON.stringify(a));".into(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(out.trim(), "[1,2,3]");
        validate_solver_scripts(components::EMBEDDED_EJS_LIB, components::EMBEDDED_EJS_CORE)
            .unwrap();
    }
}
