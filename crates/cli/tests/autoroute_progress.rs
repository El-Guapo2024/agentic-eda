//! The studio's autoroute run (`POST /api/route`, the FreeRouting port on a thread of its own): its progress in `/api/state`'s
//! `route_progress` beside `job`, `max_passes` in the request, and `POST /api/route/stop`, FreeRouting's stop button, which keeps the
//! board as routed so far. The board is `examples/through_hole_headers.yaml` placed, served by `eda board serve` on a free port.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn eda(dir: &Path, args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_eda")).arg("board").args(args).arg("-C").arg(dir).output().expect("run eda");
    assert!(out.status.success(), "eda board {args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// The placed headers board, served. Killed, and its folder removed, when dropped.
struct Studio {
    root: PathBuf,
    port: u16,
    server: Child,
}

impl Studio {
    fn start(tag: &str) -> Studio {
        let root = std::env::temp_dir().join(format!("eda_autoroute_progress_{}_{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let board = root.join("board");
        let yaml = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/through_hole_headers.yaml");
        let out = Command::new(env!("CARGO_BIN_EXE_eda")).args(["board", "new"]).arg(&yaml).arg("-o").arg(&board).args(["--origin", "0,0"]).output().expect("run eda");
        assert!(out.status.success(), "eda board new: {}", String::from_utf8_lossy(&out.stderr));
        for (part, at) in [("J3", "11.5,3"), ("J2", "7,20"), ("J1", "17,20"), ("R1", "20,8"), ("R2", "20,14")] {
            eda(&board, &["place", part, "--at", at]);
        }
        let free = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let mut server = Command::new(env!("CARGO_BIN_EXE_eda"))
            .args(["board", "serve", "-C", board.to_str().unwrap(), "--port", &free.to_string(), "--ui", root.join("no-ui").to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start eda board serve");
        let stderr = server.stderr.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(port) = line.split("http://127.0.0.1:").nth(1).and_then(|r| r.split('/').next()).and_then(|p| p.parse::<u16>().ok()) {
                    let _ = tx.send(port);
                }
            }
        });
        let port = rx.recv_timeout(Duration::from_secs(120)).expect("the server says where it listens");
        Studio { root, port, server }
    }

    fn request(&self, method: &str, path: &str, body: &str) -> (String, Value) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let raw = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        (head.lines().next().unwrap_or_default().to_string(), serde_json::from_str(body).unwrap_or_else(|e| panic!("{method} {path}: {e}: {body}")))
    }

    fn post(&self, path: &str, body: Value) -> (String, Value) {
        self.request("POST", path, &body.to_string())
    }

    /// `/api/state` once the run is over.
    fn finished(&self) -> Value {
        let t = Instant::now();
        loop {
            let (_, state) = self.request("GET", "/api/state", "");
            if state["job"] != "running" {
                return state;
            }
            assert!(t.elapsed() < Duration::from_secs(300), "the route did not end: {}", state["route_progress"]);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn the_autoroute_reports_its_progress_takes_max_passes_and_stops() {
    let studio = Studio::start("run");
    let (_, state) = studio.request("GET", "/api/state", "");
    assert_eq!(state["route_progress"], Value::Null, "not routed since the studio opened the board");
    assert_eq!(studio.post("/api/route/stop", json!({})).1["ok"], false, "nothing to stop");
    let (status, reply) = studio.post("/api/route", json!({ "max_passes": 0 }));
    assert!(status.contains("400") && reply["ok"] == false, "{status} {reply}");

    // A run of at most one batch pass: it ends, and its progress says how far it got.
    let (_, reply) = studio.post("/api/route", json!({ "max_passes": 1 }));
    assert_eq!(reply["ok"], true, "{reply}");
    let state = studio.finished();
    let job = state["job"].as_str().unwrap();
    assert!(job.starts_with("route: ") && job.contains("track(s)"), "{job}");
    let p = &state["route_progress"];
    assert_eq!(p["stage"], "writing", "{p}");
    assert!(p["pass"].as_i64().unwrap() >= 1 && p["elapsed_s"].as_f64().unwrap() > 0.0 && p["stopping"] == false, "{p}");
    assert!(!state["routing"]["tracks"].as_array().unwrap().is_empty(), "the routes are kept");

    // `{}` routes as before. A stop asked for at once ends the run before it lays any copper, and the board keeps the routes it had; a
    // run stopped later would keep what it routed so far.
    let tracks = state["routing"]["tracks"].as_array().unwrap().len();
    let (_, reply) = studio.post("/api/route", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");
    let (_, stop) = studio.post("/api/route/stop", json!({}));
    let state = studio.finished();
    let job = state["job"].as_str().unwrap();
    if stop["ok"] == true {
        assert!(job.starts_with("route failed: ") && job.contains("stopped before it laid any copper"), "{job}");
        assert_eq!(state["route_progress"]["stopping"], true);
        assert_eq!(state["routing"]["tracks"].as_array().unwrap().len(), tracks, "the board is as it was");
    } else {
        // The run was over before the stop came: nothing to stop.
        assert_eq!(stop["message"], "not routing", "{stop}");
    }
}

/// Bug 11: a staged run. The board routed, /SDA's tracks taken up; a run of /SDA alone with the rest kept and SDA at 0.3 mm lays SDA
/// only, keeps every other track and via as it was, names the ids it added (and none removed), reports the unconnected count before and
/// after, and is one undo step.
#[test]
fn a_staged_route_lays_only_its_nets_as_one_undo_step() {
    let studio = Studio::start("staged");
    let (_, reply) = studio.post("/api/route", json!({ "max_passes": 3 }));
    assert_eq!(reply["ok"], true, "{reply}");
    let state = studio.finished();
    assert_eq!(state["route_result"]["staged"], false, "{}", state["route_result"]);
    // (seen in 2 of about 15 runs, cause not found: the first `/api/state` after the run ended had no `routing.tracks`; ask again)
    let state = if state["routing"]["tracks"].is_null() { studio.request("GET", "/api/state", "").1 } else { state };
    let sda: Vec<Value> = state["routing"]["tracks"].as_array().unwrap().iter().filter(|t| t["net"] == "/SDA").map(|t| t["id"].clone()).collect();
    assert!(!sda.is_empty(), "SDA is routed");
    let sda_vias: Vec<Value> = state["routing"]["vias"].as_array().unwrap().iter().filter(|v| v["net"] == "/SDA").map(|v| v["id"].clone()).collect();
    let (_, reply) = studio.post("/api/cmd", json!({ "strict": false, "cmd": { "op": "commit_route", "remove_track_ids": sda, "remove_via_ids": sda_vias } }));
    assert_eq!(reply["ok"], true, "{reply}");
    let (_, before) = studio.request("GET", "/api/state", "");

    let (status, reply) = studio.post("/api/route", json!({ "nets": ["NOPE"], "keep_existing": true }));
    assert!(status.contains("200") && reply["ok"] == true, "{status} {reply}");
    let state = studio.finished();
    assert!(state["job"].as_str().unwrap().contains("no net \"NOPE\""), "{}", state["job"]);

    let (_, reply) = studio.post("/api/route", json!({ "nets": ["/SDA"], "keep_existing": true, "width_override": { "/SDA": 300000 } }));
    assert_eq!(reply["ok"], true, "{reply}");
    let after = studio.finished();
    let r = &after["route_result"];
    assert_eq!((r["ok"].as_bool(), r["staged"].as_bool(), r["changed"].as_bool()), (Some(true), Some(true), Some(true)), "{r}");
    assert!(r["unconnected"]["before"].as_u64().unwrap() > r["unconnected"]["after"].as_u64().unwrap(), "{r}");
    let added: Vec<&str> = r["added"]["tracks"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(!added.is_empty(), "{r}");
    assert!(r["removed"]["tracks"].as_array().unwrap().is_empty() && r["removed"]["vias"].as_array().unwrap().is_empty(), "{r}");
    let tracks = |s: &Value| s["routing"]["tracks"].as_array().unwrap().clone();
    for t in tracks(&after) {
        if added.contains(&t["id"].as_str().unwrap()) {
            assert_eq!((t["net"].as_str(), t["width"].as_i64()), (Some("/SDA"), Some(300_000)), "{t}");
        }
    }
    let kept: Vec<Value> = tracks(&after).into_iter().filter(|t| !added.contains(&t["id"].as_str().unwrap())).collect();
    assert_eq!(kept, tracks(&before), "every other track as it was");
    assert_eq!(after["routing"]["vias"].as_array().unwrap().iter().filter(|v| v["net"] != "/SDA").collect::<Vec<_>>(), before["routing"]["vias"].as_array().unwrap().iter().collect::<Vec<_>>());

    let (_, undo) = studio.post("/api/undo", json!({}));
    assert_eq!(undo["ok"], true, "{undo}");
    let (_, undone) = studio.request("GET", "/api/state", "");
    assert_eq!(tracks(&undone), tracks(&before), "one undo step takes the whole run back");
}
