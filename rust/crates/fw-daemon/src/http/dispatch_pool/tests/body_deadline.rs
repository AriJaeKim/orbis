use super::*;

/// Later than the 500 ms that used to cap the whole body.
const LATE: Duration = Duration::from_millis(700);
/// This route takes no fields, so its body is only padding.
const BODY: &[u8] = &[b' '; 16];

fn body_server() -> (Arc<LoopbackServer>, Dispatch) {
    body_server_with(None)
}

fn body_server_with(tls: Option<crate::tls::Listener>) -> (Arc<LoopbackServer>, Dispatch) {
    let (_release, wait) = mpsc::channel();
    let (entered, _) = mpsc::channel();
    let mut server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_colab_controller(Arc::new(Blocked {
            panic_once: AtomicBool::new(false),
            entered,
            release: Mutex::new(wait),
        }));
    if let Some(tls) = tls {
        // The handshake reads its key exchange mode from the toggles.
        server = server.with_toggle_store(ToggleStore::new(temp_root("http-body-tls")));
        server.tls = Some(tls);
    }
    start(server)
}

fn head(content_len: usize) -> String {
    format!(
        "POST /v1/colab/stop HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\n\
         Content-Type: application/json\r\nContent-Length: {content_len}\r\n\r\n"
    )
}

fn reply(mut client: TcpStream) -> String {
    let mut reply = String::new();
    client.read_to_string(&mut reply).unwrap();
    reply
}

#[test]
fn a_late_or_chunked_body_succeeds() {
    let (server, _dispatch) = body_server();
    let addr = server.local_addr().unwrap();
    for part_len in [BODY.len(), 4] {
        let mut client = send(addr, &head(BODY.len()));
        for part in BODY.chunks(part_len) {
            thread::sleep(LATE);
            client.write_all(part).unwrap();
        }
        let reply = reply(client);
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    }
}

#[test]
fn a_silent_or_trickled_body_is_cut_off_with_408() {
    let (server, _dispatch) = body_server();
    let addr = server.local_addr().unwrap();
    let cut_off = |client: TcpStream, begin: Instant, after: Duration| {
        let reply = reply(client);
        let took = begin.elapsed();
        assert!(reply.starts_with("HTTP/1.1 408"), "{reply}");
        assert!(reply.contains("request_body_timeout"), "{reply}");
        assert!(took >= after - Duration::from_millis(100), "{took:?}");
        assert!(took < after + Duration::from_secs(4), "{took:?}");
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            let begin = Instant::now();
            cut_off(send(addr, &(head(100) + "{")), begin, BODY_IDLE_DEADLINE);
        });
        // Never silent for long, yet the total still ends it.
        scope.spawn(|| {
            let begin = Instant::now();
            let client = send(addr, &head(100));
            let mut writer = client.try_clone().unwrap();
            // The last byte leaves well before the cut, so no reset hides the reply.
            let trickle = scope.spawn(move || {
                for _ in 0..4 {
                    writer.write_all(b" ").unwrap();
                    thread::sleep(Duration::from_secs(1));
                }
            });
            cut_off(client, begin, body_read_deadline(100));
            trickle.join().unwrap();
        });
    });
}

/// Send the body as one TLS record in pieces of `piece_len`, one every `every`, until the
/// server answers. Returns the reply and how long it took.
fn trickle_record(piece_len: usize, every: Duration) -> (String, Duration) {
    let id = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = id.cert.der().clone();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let listener = crate::tls::Listener::bind(
        0,
        vec![cert],
        rustls::pki_types::PrivatePkcs8KeyDer::from(id.signing_key.serialize_der()).into(),
    )
    .unwrap();
    let addr = listener.socket.local_addr().unwrap();
    let (server, dispatch) = body_server_with(Some(listener));
    let config = crate::tls::Mode::default().client(roots).unwrap();
    let conn =
        rustls::ClientConnection::new(config.into(), "localhost".try_into().unwrap()).unwrap();
    let mut client = rustls::StreamOwned::new(conn, send(addr, ""));
    client.write_all(head(BODY.len()).as_bytes()).unwrap();
    client.flush().unwrap();
    let begin = Instant::now();
    let mut record = Vec::new();
    client.conn.writer().write_all(BODY).unwrap();
    client.conn.write_tls(&mut record).unwrap();
    assert!(!client.conn.wants_write(), "the body must be one record");
    let mut socket = client.sock.try_clone().unwrap();
    let answered = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            for piece in record.chunks(piece_len) {
                if answered.load(Ordering::Acquire) || socket.write_all(piece).is_err() {
                    break;
                }
                thread::sleep(every);
            }
        });
        // Enough to tell the answer, and read before a late piece can reset the connection.
        let mut reply = [0; 12];
        let read = client.read_exact(&mut reply);
        let took = begin.elapsed();
        answered.store(true, Ordering::Release);
        read.unwrap();
        (String::from_utf8_lossy(&reply).into_owned(), took)
    });
    drop(dispatch);
    drop(server);
    result
}

#[test]
fn a_tls_record_in_pieces_meets_the_same_deadline() {
    thread::scope(|scope| {
        scope.spawn(|| {
            let (reply, _) = trickle_record(20, LATE);
            assert_eq!(reply, "HTTP/1.1 200");
        });
        // Never idle and never a whole record: about 18 s if only idle time counted.
        scope.spawn(|| {
            let (reply, took) = trickle_record(1, Duration::from_millis(500));
            let limit = body_read_deadline(BODY.len());
            assert_eq!(reply, "HTTP/1.1 408");
            assert!(took >= limit - Duration::from_millis(100), "{took:?}");
            assert!(took < limit + Duration::from_secs(4), "{took:?}");
        });
    });
}

#[test]
fn the_body_deadline_grows_with_size_up_to_its_limit() {
    assert_eq!(body_read_deadline(0), BODY_READ_DEADLINE_MIN);
    assert!(body_read_deadline(MAX_BODY_BYTES) > BODY_READ_DEADLINE_MIN);
    assert_eq!(body_read_deadline(usize::MAX), BODY_READ_DEADLINE_MAX);
    assert_eq!(BODY_READ_DEADLINE_MAX, Duration::from_secs(15));
}
