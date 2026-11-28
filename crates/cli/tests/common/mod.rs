use serde_json::Value;
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

pub struct Server {
    pub url: String,
    worker: thread::JoinHandle<Vec<(String, Value)>>,
}
impl Server {
    pub fn new(replies: Vec<(u16, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in replies {
                let start = Instant::now();
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && start.elapsed() < Duration::from_secs(5) =>
                        {
                            thread::sleep(Duration::from_millis(5))
                        }
                        Err(error) => panic!("missing local HTTP request: {error}"),
                    }
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut bytes = Vec::new();
                while !bytes.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    socket.read_exact(&mut byte).unwrap();
                    bytes.push(byte[0]);
                }
                let headers = String::from_utf8(bytes).unwrap();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|s| s.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                let mut payload = vec![0; length];
                socket.read_exact(&mut payload).unwrap();
                requests.push((headers, serde_json::from_slice(&payload).unwrap()));
                let body = body.to_string();
                write!(socket, "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            requests
        });
        Self { url, worker }
    }
    pub fn finish(self) -> Vec<(String, Value)> {
        self.worker.join().unwrap()
    }
}

pub fn completion(folder: Option<&str>) -> (u16, Value) {
    (
        200,
        serde_json::json!({"choices":[{"message":{"content":serde_json::json!({
        "kind":"reference", "folder":folder, "content_class":"merchant_promotion",
        "suggest_delete":true, "next_step":"", "deadline":null
    }).to_string()}}]}),
    )
}
