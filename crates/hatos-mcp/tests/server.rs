//! End-to-end: the MCP server against a fake `OpenObserve`.

use hatos_mcp::openobserve::Client;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<String>>>;

/// A fake upstream answering every connection with `body` (status 200) and recording request heads.
fn fake_upstream(body: &'static str) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { return };
            let mut buf = vec![0u8; 16384];
            let n = s.read(&mut buf).unwrap_or(0);
            // A POST body may arrive in a second read.
            let mut text = String::from_utf8_lossy(&buf[..n]).to_string();
            if text.starts_with("POST") && !text.contains("\"sql\"") {
                let n = s.read(&mut buf).unwrap_or(0);
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            log.lock().unwrap().push(text);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(reply.as_bytes());
        }
    });
    (base, seen)
}

fn start(upstream: &str) -> String {
    let client = Client::with(upstream, "default", "admin@hatos.local", "pw-secret");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            let _ = hatos_mcp::serve(listener, client).await;
        });
    });
    format!("127.0.0.1:{}", rx.recv().unwrap().port())
}

fn rpc(addr: &str, headers: &[(&str, &str)], body: &Value) -> (u16, Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut req = agent
        .post(&format!("http://{addr}/mcp"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.send(body.to_string()).unwrap();
    let code = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    (code, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn call(addr: &str, name: &str, args: &Value) -> Value {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
    rpc(addr, &[], &body).1["result"].clone()
}

#[test]
fn lists_exactly_the_seven_tools() {
    let (base, _) = fake_upstream("{}");
    let addr = start(&base);
    let (_, v) = rpc(
        &addr,
        &[],
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    );
    let mut names: Vec<String> = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "get_trace",
            "latency_summary",
            "list_dashboards",
            "list_instances",
            "query_metrics",
            "search_logs",
            "search_traces"
        ]
    );
}

#[test]
fn search_traces_calls_upstream_with_validated_sql() {
    let (base, seen) = fake_upstream("{\"hits\":[{\"operation_name\":\"input.key\"}]}");
    let addr = start(&base);
    let r = call(
        &addr,
        "search_traces",
        &json!({"instance":"qemu-2222","operation":"input.key","limit":5}),
    );
    assert_ne!(r["isError"], json!(true), "{r}");
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("input.key")
    );
    let req = seen.lock().unwrap()[0].clone();
    assert!(
        req.starts_with("POST /api/default/_search?type=traces"),
        "{req}"
    );
    assert!(
        req.contains("service_host_name = 'qemu-2222'") && req.contains("\"size\":5"),
        "{req}"
    );
}

#[test]
fn invalid_argument_is_a_tool_error_without_upstream_call() {
    let (base, seen) = fake_upstream("{}");
    let addr = start(&base);
    let r = call(&addr, "search_traces", &json!({"instance":"x' OR '1'='1"}));
    assert_eq!(r["isError"], json!(true), "{r}");
    let text = r["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("invalid instance") && !text.contains("OR"),
        "{text}"
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn upstream_down_is_a_tool_error() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let addr = start(&dead);
    let r = call(&addr, "list_instances", &json!({}));
    assert_eq!(r["isError"], json!(true), "{r}");
    let text = r["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, "OpenObserve is not reachable");
    // The server keeps serving afterwards, and never reveals the password.
    let again = call(&addr, "list_dashboards", &json!({}));
    assert!(!again.to_string().contains("pw-secret"));
}

#[test]
fn rejects_foreign_host_and_origin() {
    let (base, _) = fake_upstream("{}");
    let addr = start(&base);
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    assert_eq!(rpc(&addr, &[("Host", "evil.example")], &list).0, 403);
    assert_eq!(
        rpc(&addr, &[("Origin", "http://evil.example")], &list).0,
        403
    );
    assert_eq!(rpc(&addr, &[], &list).0, 200);
}

#[test]
fn refuses_non_loopback_bind() {
    for bad in [
        "0.0.0.0:5090",
        "192.168.1.199:5090",
        "[::]:5090",
        "nonsense",
        "127.0.0.1",
    ] {
        assert!(hatos_mcp::parse_bind(bad).is_err(), "{bad}");
    }
    for ok in ["127.0.0.1:0", "[::1]:5090", "127.0.0.1:5090"] {
        assert!(hatos_mcp::parse_bind(ok).is_ok(), "{ok}");
    }
}
