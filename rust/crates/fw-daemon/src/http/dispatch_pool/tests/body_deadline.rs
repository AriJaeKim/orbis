use super::*;

/// Later than the 500 ms that used to cap the whole body.
const LATE: Duration = Duration::from_millis(700);
/// This route takes no fields, so its body is only padding.
const BODY: &[u8] = &[b' '; 16];

fn body_server() -> (Arc<LoopbackServer>, Dispatch) {
    let (_release, wait) = mpsc::channel();
    let (entered, _) = mpsc::channel();
    start(
        LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
            .unwrap()
            .with_colab_controller(Arc::new(Blocked {
                panic_once: AtomicBool::new(false),
                entered,
                release: Mutex::new(wait),
            })),
    )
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

#[test]
fn the_body_deadline_grows_with_size_up_to_its_limit() {
    assert_eq!(body_read_deadline(0), BODY_READ_DEADLINE_MIN);
    assert!(body_read_deadline(MAX_BODY_BYTES) > BODY_READ_DEADLINE_MIN);
    assert_eq!(body_read_deadline(usize::MAX), BODY_READ_DEADLINE_MAX);
    assert_eq!(BODY_READ_DEADLINE_MAX, Duration::from_secs(15));
}
