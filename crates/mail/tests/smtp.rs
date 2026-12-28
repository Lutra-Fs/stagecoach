use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};
pub fn smtp(disconnect: bool) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let messages = Arc::new(Mutex::new(vec![]));
    let captured = messages.clone();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(b"220 example.test ready\r\n").unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let reply = match line.split_whitespace().next().unwrap() {
                "EHLO" => "250-example.test\r\n250 AUTH PLAIN\r\n",
                "AUTH" => "235 accepted\r\n",
                "MAIL" | "RCPT" => "250 ok\r\n",
                "DATA" => {
                    stream.write_all(b"354 ready\r\n").unwrap();
                    let mut data = String::new();
                    while !data.ends_with("\r\n.\r\n") {
                        assert_ne!(reader.read_line(&mut data).unwrap(), 0)
                    }
                    captured.lock().unwrap().push(data);
                    if disconnect {
                        break;
                    }
                    "250 queued\r\n"
                }
                "QUIT" => "221 bye\r\n",
                _ => panic!("unexpected SMTP command"),
            };
            if stream.write_all(reply.as_bytes()).is_err() {
                break;
            }
        }
    });
    (port, messages)
}
