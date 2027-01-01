// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm, Five's custom fork] newview/idmcpconnection.cpp, newview/idmcpserver.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// See NOTICE.md.

//! The wire format follows Five's embedded server. Network threads only
//! exchange owned JSON with the frame loop. No viewer lock around socket I/O.
use super::{Value, json};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(super) struct Request {
    pub name: String,
    pub args: Value,
    pub id: Value,
    pub reply: Sender<Value>,
    pub deadline: Instant,
    pub cancelled: Arc<AtomicBool>,
}
pub(super) struct Server {
    pub incoming: Receiver<Request>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            w.thread().unpark();
        }
    }
}
impl Server {
    pub fn start(port: u16) -> io::Result<Self> {
        Self::listen(TcpListener::bind((Ipv4Addr::LOCALHOST, port))?)
    }
    fn listen(socket: TcpListener) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        let (send, incoming) = bounded(16);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::Builder::new().name("MCP listener".into()).spawn(move || {
            while !flag.load(Ordering::Acquire) {
                match socket.accept() {
                    Ok((stream, addr)) if addr.ip().is_loopback() && Arc::strong_count(&flag) < 18 => {
                        let send = send.clone();
                        let flag = flag.clone();
                        let _ = thread::Builder::new().name("MCP request".into()).spawn(move || {
                            let _ = serve(stream, send, &flag);
                        });
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::park_timeout(Duration::from_millis(20)),
                    Err(_) => break,
                }
            }
        })?;
        Ok(Self {
            incoming,
            stop,
            worker: Some(worker),
        })
    }
}
fn local(s: &str) -> bool {
    let (host, port) = s.split_once(':').map_or((s, None), |(h, p)| (h, Some(p)));
    (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1") && port.is_none_or(|p| p.parse::<u16>().is_ok())
}
fn headers(buf: &[u8]) -> Result<Option<(usize, usize)>, u16> {
    let mut fields = [httparse::EMPTY_HEADER; 32];
    let mut r = httparse::Request::new(&mut fields);
    let httparse::Status::Complete(offset) = r.parse(buf).map_err(|_| 400u16)? else {
        return Ok(None);
    };
    if r.method != Some("POST") {
        return Err(405);
    }
    if r.path != Some("/mcp") {
        return Err(404);
    }
    let mut host = false;
    let mut len = None;
    let mut json = false;
    for (k, v) in r
        .headers
        .iter()
        .map(|h| (h.name.to_ascii_lowercase(), std::str::from_utf8(h.value).unwrap_or("").trim()))
    {
        match k.as_str() {
            "host" if host || !local(v) => return Err(403),
            "host" => host = true,
            "origin" if !v.strip_prefix("http://").or_else(|| v.strip_prefix("https://")).is_some_and(local) => return Err(403),
            "transfer-encoding" => return Err(400),
            "content-length" if len.is_some() => return Err(400),
            "content-length" => len = Some(v.parse::<usize>().map_err(|_| 400u16)?),
            "content-type" => {
                json = v
                    .split(';')
                    .next()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
            }
            _ => {}
        }
    }
    if !host {
        return Err(403);
    }
    if !json {
        return Err(415);
    }
    let len = len.ok_or(411u16)?;
    if len > 1024 * 1024 {
        return Err(413);
    }
    Ok(Some((offset, len)))
}
fn respond(s: &mut TcpStream, status: u16, body: &str) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        _ => "Rejected",
    };
    write!(
        s,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
fn serve(mut s: TcpStream, send: Sender<Request>, stop: &AtomicBool) -> io::Result<()> {
    let end = Instant::now() + Duration::from_secs(5);
    s.set_write_timeout(Some(Duration::from_secs(4)))?;
    let mut data = Vec::new();
    let mut buf = [0; 4096];
    let mut body = None;
    loop {
        if stop.load(Ordering::Acquire) || Instant::now() >= end {
            return Ok(());
        }
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        let n = s.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        data.extend_from_slice(&buf[..n]);
        if body.is_none() {
            match headers(&data) {
                Ok(h) => body = h,
                Err(status) => return respond(&mut s, status, ""),
            }
            if body.is_none() && data.len() > 16384 {
                return respond(&mut s, 431, "");
            }
        }
        if let Some((start, len)) = body
            && data.len() >= start + len
        {
            data.truncate(start + len);
            let Ok(r) = serde_json::from_slice::<Value>(&data[start..]) else {
                return respond(&mut s, 200, &error(Value::Null, -32700, "Parse error").to_string());
            };
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let id = r["id"].clone();
            if r["jsonrpc"] != "2.0" || !r["method"].is_string() || !(id.is_string() || id.is_number() || id.is_null()) {
                return respond(&mut s, 200, &error(Value::Null, -32600, "Invalid request").to_string());
            }
            if r.get("id").is_none() {
                return respond(&mut s, 202, "");
            }
            let result = match r["method"].as_str().unwrap_or_default() {
                "initialize" => {
                    json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"aurora-mcp","version":env!("CARGO_PKG_VERSION")}})
                }
                "ping" => json!({}),
                "tools/list" => json!({"tools":super::tools()}),
                "tools/call" => {
                    let name = r["params"]["name"].as_str().unwrap_or_default().to_string();
                    let args = r["params"].get("arguments").cloned().unwrap_or_else(|| json!({}));
                    let (reply, rx) = bounded(1);
                    let cancelled = Arc::new(AtomicBool::new(false));
                    let timeout = match name.as_str() {
                        "upload.mesh" => 1500,
                        "upload.image" | "upload.material" | "upload.animation" | "upload.sound" => 300,
                        "object.rez" | "object.create" | "object.attach" | "object.take" => 35,
                        "movement.walkTo" => 150,
                        "movement.teleport" => 65,
                        "movement.sit" => 40,
                        "chat.replies" | "im.replies" => 35,
                        "agent.control" | "agent.gameControl" | "object.touch" => 70,
                        _ => 30,
                    };
                    let deadline = Instant::now() + Duration::from_secs(timeout);
                    let req = Request {
                        name,
                        args,
                        id: id.clone(),
                        reply,
                        deadline,
                        cancelled: cancelled.clone(),
                    };
                    if send.try_send(req).is_err() {
                        return respond(&mut s, 200, &error(id, -32006, "Busy").to_string());
                    }
                    let mut stream = false;
                    loop {
                        if stop.load(Ordering::Acquire) {
                            cancelled.store(true, Ordering::Release);
                            return Ok(());
                        }
                        let answer = match rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(value) => value,
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => error(id.clone(), -32003, "Session ended"),
                            Err(_) if Instant::now() >= deadline => error(id.clone(), -32001, "Timed out"),
                            Err(_) => {
                                if !stream {
                                    if let Err(e)=s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"){cancelled.store(true,Ordering::Release);return Err(e)}
                                    stream = true;
                                }
                                s.set_nonblocking(true)?;
                                let peek = s.peek(&mut [0; 1]);
                                s.set_nonblocking(false)?;
                                if matches!(peek, Ok(0)) || peek.is_err_and(|e| e.kind() != io::ErrorKind::WouldBlock) {
                                    cancelled.store(true, Ordering::Release);
                                    return Ok(());
                                }
                                continue;
                            }
                        };
                        if stream {
                            return write!(s, "event: message\ndata: {answer}\n\n");
                        }
                        return respond(&mut s, 200, &answer.to_string());
                    }
                }
                _ => return respond(&mut s, 200, &error(id, -32601, "Unknown method").to_string()),
            };
            return respond(&mut s, 200, &json!({"jsonrpc":"2.0","id":id,"result":result}).to_string());
        }
    }
}
fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_only() {
        let request = |host: &str, extra: &str| {
            headers(
                format!("POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: 10\r\n{extra}\r\n")
                    .as_bytes(),
            )
        };
        assert!(request("127.0.0.1:33777", "").unwrap().is_some());
        assert_eq!(request("localhost.evil", ""), Err(403));
        assert_eq!(request("localhost", "Origin: https://elsewhere.example\r\n"), Err(403));
        assert_eq!(request("localhost", "Content-Length: 4\r\n"), Err(400));
        assert_eq!(request("localhost", "Transfer-Encoding: chunked\r\n"), Err(400));
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    fn call(port: u16, request: Value) -> String {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let body = request.to_string();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        response
    }
    #[test]
    fn offline_initialize_discover_and_call() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = Server::listen(listener).unwrap();
        let init = call(port, json!({"id":"init","jsonrpc":"2.0","method":"initialize"}));
        assert!(init.contains("2025-06-18"));
        assert!(call(port, json!({"jsonrpc":"2.0","method":"notifications/initialized"})).starts_with("HTTP/1.1 202"));
        let list = call(port, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
        assert!(list.contains("rlv.canDo"));
        let client = thread::spawn(move || call(port, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ping"}})));
        let request = server.incoming.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(request.name, "ping");
        request.reply.send(json!({"id":3,"jsonrpc":"2.0","result":{"pong":true}})).unwrap();
        let answer = client.join().unwrap();
        assert!(answer.contains("\"pong\":true"));
    }
}
