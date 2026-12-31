use super::*;
use super::http::read_reply;
use super::r2::sign_v4;
use std::sync::Mutex;

type Log = Arc<Mutex<Vec<String>>>;

/// Answers in order and records `METHOD path headers body`.
fn script(answers: Vec<(u16, Option<&'static str>, String)>) -> (Box<Transport>, Log) {
    let log = Log::default();
    let seen = log.clone();
    let answers = Mutex::new(answers.into_iter());
    let send = move |method: &str, url: &Url, headers: &Headers, body: &[u8], _: Instant| {
        let path = &url[Position::BeforePath..];
        let body = String::from_utf8_lossy(body);
        seen.lock().unwrap().push(format!("{method} {path} {headers:?} {body}"));
        let (status, etag, body) = answers.lock().unwrap().next().expect("unexpected request");
        let date = (status == 403).then(|| Utc::now() + TimeDelta::hours(1));
        Ok(Reply { status, etag: etag.map(Into::into), date, body: body.into_bytes() })
    };
    (Box::new(send), log)
}

fn r2(answers: Vec<(u16, Option<&'static str>, String)>) -> (R2, Log) {
    let (send, log) = script(answers);
    let client = R2::new("account1", "bucket-1", "KEY1".into(), "not-a-real-secret".into()).unwrap();
    (R2 { send, ..client }, log)
}
fn github(answers: Vec<(u16, Option<&'static str>, String)>) -> (GitHub, Log) {
    let (send, log) = script(answers);
    let client = GitHub::new("example/leases", "not-a-real-token".into()).unwrap();
    (GitHub { send, ..client }, log)
}

#[test]
fn signature_matches_the_published_aws_example() {
    let empty = hex::encode(Sha256::digest(b""));
    let headers = [
        ("host", "examplebucket.s3.amazonaws.com"),
        ("range", "bytes=0-9"),
        ("x-amz-content-sha256", empty.as_str()),
        ("x-amz-date", "20130524T000000Z"),
    ];
    let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    let auth = sign_v4(concat!("AKIA", "IOSFODNN7EXAMPLE"), secret, "us-east-1", "GET", "/test.txt", &headers);
    assert!(auth.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"));
}

#[test]
fn r2_swaps_only_the_version_it_read() {
    let (store, log) = r2(vec![
        (200, Some("\"v1\""), "body".into()),
        (200, None, String::new()),
        (404, None, String::new()),
        (200, None, String::new()),
        (412, None, String::new()),
        (500, None, String::new()),
    ]);
    let record = store.read("c1").unwrap().unwrap();
    assert_eq!(record, Record { tag: "\"v1\"".into(), body: b"body".into() });
    assert_eq!(store.swap("c1", Some(&record.tag), b"next"), Ok(true));
    assert_eq!(store.read("c1"), Ok(None));
    assert_eq!(store.swap("c1", None, b"first"), Ok(true));
    assert_eq!(store.swap("c1", None, b"late"), Ok(false));
    assert_eq!(store.swap("c1", None, b"late"), Err(WitnessError::Refused(500)));
    let log = log.lock().unwrap();
    assert!(log[1].starts_with("PUT /bucket-1/orbis-lease-c1.json "));
    assert!(log[1].contains(r#"("if-match", "\"v1\"")"#));
    assert!(log[3].contains(r#"("if-none-match", "*")"#));
    assert!(log.iter().all(|line| !line.contains("not-a-real-secret")));
}

#[test]
fn r2_requires_one_strong_etag() {
    for tag in [None, Some("*"), Some("W/\"v1\""), Some("\"a\",\"b\"")] {
        let (store, _) = r2(vec![(200, tag, String::new())]);
        assert_eq!(store.read("c"), Err(WitnessError::InvalidReply));
        if tag.is_some() { assert_eq!(store.swap("c", tag, b"next"), Err(WitnessError::InvalidReply)); }
    }
}

#[test]
fn r2_signs_again_once_when_the_wall_clock_is_wrong() {
    let (store, log) = r2(vec![(403, None, String::new()), (404, None, String::new())]);
    assert_eq!(store.read("c1"), Ok(None));
    assert_eq!(log.lock().unwrap().len(), 2);
    let (store, _) = r2(vec![(403, None, String::new()), (403, None, String::new())]);
    assert_eq!(store.read("c1"), Err(WitnessError::Refused(403)));
}

#[test]
fn github_adds_a_commit_and_never_forces() {
    let sha = |c: &str| c.repeat(40);
    let object = |c: &str| json!({"sha": sha(c)}).to_string();
    let (store, log) = github(vec![
        (200, None, json!({"object": {"sha": sha("a")}}).to_string()),
        (200, None, "body".into()),
        (201, None, object("b")),
        (201, None, object("c")),
        (200, None, json!({"object":{"sha":sha("c")}}).to_string()),
        (201, None, object("b")),
        (201, None, object("c")),
        (422, None, String::new()),
        (404, None, String::new()),
        (201, None, object("b")),
        (201, None, object("c")),
        (201, None, json!({"object":{"sha":sha("c")}}).to_string()),
        (201, None, object("b")),
        (201, None, object("c")),
        (200, None, json!({"object":{"sha":sha("d")}}).to_string()),
        (401, None, String::new()),
    ]);
    let record = store.read("c1").unwrap().unwrap();
    assert_eq!(record, Record { tag: sha("a"), body: b"body".into() });
    assert_eq!(store.swap("c1", Some(&record.tag), b"next"), Ok(true));
    assert_eq!(store.swap("c1", Some(&record.tag), b"late"), Ok(false));
    assert_eq!(store.read("c1"), Ok(None));
    assert_eq!(store.swap("c1", None, b"first"), Ok(true));
    assert_eq!(store.swap("c1", Some(&record.tag), b"wrong tip"), Ok(false));
    assert_eq!(store.swap("c1", None, b"first"), Err(WitnessError::Refused(401)));
    let log = log.lock().unwrap();
    assert!(log[1].contains(&format!("/contents/lease.json?ref={}", sha("a"))));
    assert!(log[3].contains(&format!(r#""parents":["{}"]"#, sha("a"))));
    assert!(log[4].starts_with("PATCH /repos/example/leases/git/refs/heads/orbis-lease-c1 "));
    assert!(log[4].contains(r#""force":false"#));
    assert!(log[11].starts_with("POST /repos/example/leases/git/refs "));
}

#[test]
fn replies_are_complete_or_refused() {
    let whole = |raw: &str| read_reply(&mut raw.as_bytes()).map(|r| (r.status, r.body));
    let ok = |body: &str| Ok((200, body.as_bytes().to_vec()));
    assert_eq!(whole("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"), ok("ok"));
    let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n1;x=y\r\n!\r\n0\r\n\r\n";
    assert_eq!(whole(chunked), ok("ok!"));
    assert_eq!(whole("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"), ok(""));
    let interim = |n: usize| {
        whole(&("HTTP/1.1 103 Early Hints\r\n\r\n".repeat(n) + "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"))
    };
    assert_eq!(interim(MAX_INTERIM_REPLIES), ok(""));
    assert_eq!(interim(MAX_INTERIM_REPLIES + 1), Err(WitnessError::InvalidReply));
    for bad in [
        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\nok",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\nok",
        "HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nokay",
        "HTTP/1.1 200 OK\r\n\r\nok",
        "not http\r\n\r\n",
        "",
    ] {
        assert_eq!(whole(bad), Err(WitnessError::InvalidReply), "{bad:?}");
    }
}

#[test]
fn configuration_is_complete_or_ignored() {
    let r2 = [
        ("ORBIS_WITNESS_R2_ACCOUNT_ID", "account1"),
        ("ORBIS_WITNESS_R2_BUCKET", "bucket-1"),
        ("ORBIS_WITNESS_R2_ACCESS_KEY_ID", "KEY1"),
        ("ORBIS_WITNESS_R2_SECRET_ACCESS_KEY", "not-a-real-secret"),
    ];
    let github = [
        ("ORBIS_WITNESS_GITHUB_REPO", "Example/Leases"),
        ("ORBIS_WITNESS_GITHUB_TOKEN", "not-a-real-token"),
    ];
    let id = |vars: &[(&str, &str)]| {
        let find = |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned());
        from_lookup(&find).map(|w| w.id().to_owned())
    };
    assert_eq!(id(&[]), None);
    let (cloud, hub) = (id(&r2).unwrap(), id(&github).unwrap());
    assert_ne!(cloud, hub);
    let shouted = [("ORBIS_WITNESS_R2_ACCOUNT_ID", "ACCOUNT1"), ("ORBIS_WITNESS_R2_BUCKET", "Bucket-1"), r2[2], r2[3]];
    assert_eq!(id(&shouted), Some(cloud.clone()));
    assert_eq!(id(&[&r2[..], &github[..]].concat()), Some(cloud));
    assert_eq!(id(&[github[0], ("ORBIS_WITNESS_GITHUB_TOKEN", "rotated")]), Some(hub));
    // Half a setup must not quietly switch to the other store.
    assert_eq!(id(&[&r2[..3], &github[..]].concat()), None);
    for repo in ["leases", "a/b/c", "../x", "a/..", "a b/c", "a/b?c"] {
        assert_eq!(id(&[("ORBIS_WITNESS_GITHUB_REPO", repo), github[1]]), None, "{repo}");
    }
    assert_eq!(id(&[github[0], ("ORBIS_WITNESS_GITHUB_TOKEN", "a\r\nb: c")]), None);
}
