// Run the same checks against Cargo's executable and the unpacked release in CI.
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

const KEY: &str = "disposable-loopback-test-only-key-12345";

fn serve(mut stream: TcpStream, hot: &Value, codex: &Value, reject: bool, pushes: &mut Vec<Value>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let headers: Vec<_> = reader
        .by_ref()
        .lines()
        .map_while(Result::ok)
        .take_while(|s| !s.is_empty())
        .collect();
    let (status, data) = match line.trim() {
        "GET /hot HTTP/1.1" => ("200 OK", hot.clone()),
        "GET /codex HTTP/1.1" => ("200 OK", codex.clone()),
        "POST /v1/devices/phone_1/messages HTTP/1.1" => {
            assert!(
                headers
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&format!("authorization: Bearer {KEY}")))
            );
            let size: usize = headers
                .iter()
                .find_map(|h| {
                    h.to_ascii_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse()
                        .ok()
                })
                .unwrap();
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            pushes.push(serde_json::from_slice(&body).unwrap());
            if reject {
                ("503 Unavailable", json!({"error":KEY}))
            } else {
                ("200 OK", json!({"request_id":"accepted"}))
            }
        }
        other => panic!("unexpected request {other}"),
    };
    if line.starts_with("GET ") {
        assert!(headers.iter().all(|h| !h.contains(KEY)));
    }
    let body = data.to_string();
    write!(stream,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
}

fn run(dir: &Path, hot: Value, codex: Value, reject: bool, enabled: bool) -> (Output, Vec<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let config = env::var_os("TIBO_CONFIG").unwrap_or_else(|| "deploy/config.example.toml".into());
    let mut template = fs::read_to_string(config).unwrap();
    if enabled {
        template = template
            .replace("enabled = false", "enabled = true")
            .replace("http://127.0.0.1:8080", &origin)
            .replace("replace_with_installation_id", "phone_1")
            .replace("# api_key_file =", "api_key_file =");
        fs::write(dir.join("push.key"), KEY).unwrap();
    }
    template.push_str(&format!(
        "\n[sources]\nhaihot = \"{origin}/hot\"\ncodex_resets = \"{origin}/codex\"\n"
    ));
    let config = dir.join("config.toml");
    fs::write(&config, template).unwrap();
    let done = AtomicBool::new(false);
    thread::scope(|s| {
        let server = s.spawn(|| {
            let mut pushes = Vec::new();
            while !done.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => serve(stream, &hot, &codex, reject, &mut pushes),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            pushes
        });
        let bin =
            env::var_os("TIBO_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_tibo-reset").into());
        let output = Command::new(bin)
            .env_remove("PUSH_API_KEY")
            .arg("--config")
            .arg(config)
            .args(["--changes-only", "--json"])
            .output()
            .unwrap();
        done.store(true, Ordering::Release);
        let pushes = server.join().unwrap();
        assert!(!String::from_utf8_lossy(&output.stderr).contains(KEY));
        assert!(!String::from_utf8_lossy(&output.stdout).contains(KEY));
        (output, pushes)
    })
}

fn hot(current: Value, latest: Value) -> Value {
    json!({"checkedAt":Utc::now(), "current":current, "lastLanded":latest})
}

fn codex(latest: Value) -> Value {
    json!({"meta":{"generated_at":Utc::now()},"data":{"scheduled_reset":null,"latest_reset":latest}})
}

#[test]
fn external_cron_and_honor_gateway() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let empty = hot(Value::Null, Value::Null);
    let idle = codex(Value::Null);
    let (first, pushes) = run(dir, empty.clone(), idle.clone(), false, true);
    assert!(first.status.success() && pushes.is_empty(), "{first:?}");
    let state = dir.join("state.json");
    let baseline = fs::read(&state).unwrap();
    let url = "https://x.com/thsottiaux/status/123";
    let event = json!({"id":"a","type":"direct_reset","status":"announced","posts":[{"url":url}]});
    let scheduled = hot(event.clone(), Value::Null);
    let (rejected, pushes) = run(dir, scheduled.clone(), idle.clone(), true, true);
    assert!(!rejected.status.success());
    assert_eq!(pushes.len(), 1);
    assert_eq!(fs::read(&state).unwrap(), baseline);
    let (retry, pushes) = run(dir, scheduled.clone(), idle.clone(), false, true);
    assert!(retry.status.success(), "{retry:?}");
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0]["kind"], "notification");
    assert!(pushes[0]["body"].as_str().unwrap().contains("待确认"));
    let (again, pushes) = run(dir, scheduled.clone(), idle.clone(), false, true);
    assert!(again.status.success() && again.stdout.is_empty() && pushes.is_empty());
    let (partial, pushes) = run(dir, json!({}), idle.clone(), false, true);
    assert!(partial.status.success() && pushes.is_empty());
    let (_, pushes) = run(dir, scheduled, idle, false, true);
    assert!(pushes.is_empty());
    let mut landed = event;
    landed["status"] = json!("confirmed");
    let posted = codex(
        json!({"id":"123","reset_type":"regular","announced_at":"2026-12-27T00:00:00Z",
        "source":{"type":"x_post","url":url}}),
    );
    let (confirmed, pushes) = run(dir, hot(Value::Null, landed), posted, false, true);
    assert!(confirmed.status.success());
    assert_eq!(pushes.len(), 1);
    assert_eq!(
        pushes[0]["body"]
            .as_str()
            .unwrap()
            .matches("额度重置")
            .count(),
        1
    );
    let (failed, pushes) = run(dir, json!({}), json!({}), false, true);
    assert!(!failed.status.success() && pushes.is_empty());
}

#[test]
fn default_config_runs_without_credentials_and_excludes_parallel_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (output, pushes) = run(
        dir,
        hot(Value::Null, Value::Null),
        codex(Value::Null),
        false,
        false,
    );
    assert!(output.status.success() && pushes.is_empty(), "{output:?}");
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(parsed["sources"]["HaiHot"]["current"].is_null());
    assert!(parsed["sources"]["Codex Resets"]["latest"].is_null());
    let lock = fs::File::open(dir.join("state.json.lock")).unwrap();
    lock.lock().unwrap();
    let (busy, pushes) = run(dir, json!({}), json!({}), false, false);
    assert!(!busy.status.success() && pushes.is_empty());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("加锁"));
}
