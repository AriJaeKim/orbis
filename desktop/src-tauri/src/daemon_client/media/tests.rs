use super::*;
use crate::daemon_client::{
    build_request, validate_local_api, MAX_REQUEST_BODY_BYTES, MAX_RESPONSE_BYTES,
};
use serde_json::json;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const PNG_URL: &str = "data:image/png;base64,iVBORw0KGgo=";

fn image_response(mime: &str, body: &[u8]) -> Vec<u8> {
    let mut reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {mime}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    reply.extend_from_slice(body);
    reply
}

#[test]
fn only_fixed_targets_and_one_encoded_query_value() {
    assert_eq!(
        image_target("local", "workspace://demo/output/雪 +& sun.png").unwrap(),
        "/v1/media/local?path=workspace%3A%2F%2Fdemo%2Foutput%2F%E9%9B%AA%20%2B%26%20sun.png"
    );
    assert_eq!(
        image_target("local", r"C:\Images\100%.JPEG").unwrap(),
        "/v1/media/local?path=C%3A%5CImages%5C100%25.JPEG"
    );
    assert_eq!(
        image_target("local", "/v1/uploads/att-foo.png").unwrap(),
        "/v1/media/local?path=%2Fv1%2Fuploads%2Fatt-foo.png"
    );
    assert_eq!(
        image_target("t3", "img-abc_12").unwrap(),
        "/v1/integrations/t3/attachments/img-abc_12"
    );
    assert!(image_target("t3", &"x".repeat(256)).is_ok());
    assert!(image_target("t3", &"x".repeat(257)).is_err());
    assert!(image_target("local", &format!("{}.gif", "雪".repeat(1000))).is_err());
    assert!(image_target("url", "x.png").is_err());
    for id in [
        "", "-id", "a/b", "a.b", "..", "id?x", "a%2Fb", "a\r\nx", "雪",
    ] {
        assert!(image_target("t3", id).is_err());
    }
    for path in [
        "",
        "https://localhost/x.png",
        "file:///tmp/x.png",
        "//host/x.png",
        r"\\host\x.png",
        "../a.png",
        "a%2Fb.png",
        "/v1/status.png",
        "/v1/uploads/x.png",
        "x.svg",
        "x\r\ny.png",
        "x?path=z.png",
        "x#y.png",
        "workspace:///a.png",
    ] {
        assert!(image_target("local", path).is_err());
    }
}

#[test]
fn upload_uses_json_and_the_existing_authenticated_request_builder() {
    let (body, size) = upload_body(PNG_URL, Some("雪\".png")).unwrap();
    assert_eq!(size, PNG.len());
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"data_url": PNG_URL, "name": "雪\".png"})
    );
    let api = validate_local_api(&json!({"http_port": 12345, "token": "x".repeat(32)}))
        .unwrap()
        .unwrap();
    let request = build_request(&api, "POST", ROUTE_ATTACHMENTS, Some(&body));
    assert!(request.starts_with(
        b"POST /v1/attachments HTTP/1.1\r\nHost: 127.0.0.1:12345\r\nAuthorization: Bearer "
    ));
    assert!(request.ends_with(&body));
    let (doc, size) = upload_body("data:text/plain;charset=utf-8;base64,QQ==", None).unwrap();
    assert_eq!(size, 1);
    assert!(serde_json::from_slice::<Value>(&doc).unwrap()["name"].is_null());
}

#[test]
fn separate_caps_and_invalid_uploads() {
    assert_eq!(MAX_REQUEST_BODY_BYTES, 64 * 1024);
    assert_eq!(MAX_RESPONSE_BYTES, 2 * 1024 * 1024);
    for url in [
        "",
        "data:image/png;base64,",
        "data:image/tiff;base64,QQ==",
        "data:image/png,QQ==",
        "data:image/png;base64,Q=Q=",
        "data:image/png;base64,====",
        "data:image/png;base64,abc",
        "data:image/png;base64,a b=",
    ] {
        assert!(upload_body(url, None).is_err());
    }
    assert!(upload_body(PNG_URL, Some(&"a".repeat(MAX_NAME_BYTES + 1))).is_err());
    let mut url = format!("data:text/plain;base64,{}", "A".repeat(MAX_BASE64_BYTES));
    assert_eq!(upload_body(&url, None).unwrap().1, MAX_UPLOAD_BYTES);
    url.push_str("AA==");
    assert!(upload_body(&url, None).is_err());
}

#[test]
fn only_canonical_receipt_fields_cross_ipc() {
    let receipt = json!({"ok":true,"schema_version":1,"upload_id":"att-a.png","name":"","mime":"image/png","bytes":8});
    let mut input = receipt.as_object().unwrap().clone();
    input.insert("private_path".into(), json!("omitted"));
    assert_eq!(checked_receipt(input.clone(), 8).unwrap(), receipt);
    for (key, bad) in [
        ("ok", json!(false)),
        ("bytes", json!(9)),
        ("mime", json!("text/html")),
        ("upload_id", json!("att-../a.png")),
        ("name", json!("/private/a.png")),
    ] {
        let mut invalid = input.clone();
        invalid.insert(key.into(), bad);
        assert!(checked_receipt(invalid, 8).is_err());
    }
    let wrong_schema = b"HTTP/1.1 200 OK\r\n\r\n{\"schema_version\":2}";
    assert_eq!(
        parse_object_exchange(Ok(wrong_schema.to_vec()), "POST", true)
            .unwrap_err()
            .code,
        DaemonErrorCode::SchemaMismatch
    );
    let redirect = b"HTTP/1.1 307 Redirect\r\nLocation: /other\r\n\r\n";
    assert!(parse_object_exchange(Ok(redirect.to_vec()), "POST", true).is_err());
}

#[test]
fn image_replies_require_matching_raster_signatures_and_standard_padding() {
    assert_eq!(
        image_reply(&image_response("image/png", PNG)).unwrap(),
        PNG_URL
    );
    for (mime, bytes) in [
        ("image/jpeg", &b"\xff\xd8\xff\xff"[..]),
        ("image/gif", b"GIF87a"),
        ("image/gif", b"GIF89a"),
        ("image/webp", b"RIFF1234WEBP"),
    ] {
        let url = image_reply(&image_response(mime, bytes)).unwrap();
        let (prefix, encoded) = url.split_once(',').unwrap();
        assert_eq!(prefix, format!("data:{mime};base64"));
        assert_eq!(crate::license_diag::base64_decode(encoded).unwrap(), bytes);
    }
    assert_eq!(
        raster_data_url("image/jpeg", b"\xff\xd8\xff\xff"),
        "data:image/jpeg;base64,/9j//w=="
    );
}

#[test]
fn rejects_redirects_bad_framing_oversize_and_mislabeled_images() {
    for response in [
        image_response("image/svg+xml", b"<svg/>"),
        image_response("image/png", b"<svg/>"),
        image_response("image/jpeg", PNG),
        image_response("image/gif\r\nContent-Type: image/gif", b"GIF89a"),
        image_response("image/gif\r\nTransfer-Encoding: chunked", b"GIF89a"),
        b"HTTP/1.1 200 OK\r\nContent-Type: image/gif\r\nContent-Length: 7\r\n\r\nGIF89a".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Type: image/gif\r\n\r\nGIF89a".to_vec(),
        b"HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Type: image/gif\r\nContent-Length: 6\r\n\r\nGIF89a".to_vec(),
    ] {
        assert!(image_reply(&response).is_err());
    }
    let mut reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n\r\n",
        MAX_IMAGE_BYTES + 1
    )
    .into_bytes();
    let head = reply.len();
    reply.extend_from_slice(PNG);
    reply.resize(head + MAX_IMAGE_BYTES + 1, 0);
    assert_eq!(
        image_reply(&reply).unwrap_err().code,
        DaemonErrorCode::ResponseTooLarge
    );
    assert_eq!(
        image_reply(b"HTTP/1.1 401 Unauthorized\r\n\r\nprivate")
            .unwrap_err()
            .code,
        DaemonErrorCode::Unauthorized
    );
}

#[test]
fn workspace_reads_split_the_root_and_refuse_traversal() {
    let target = |value| workspace_target(value).unwrap();
    assert_eq!(
        target("workspace://demo/src/a b.rs"),
        "/v1/workspace/file?root=demo&path=src%2Fa%20b.rs"
    );
    assert_eq!(
        target("C:/work/a&root=x.md"),
        "/v1/workspace/file?root=&path=C%3A%2Fwork%2Fa%26root%3Dx.md"
    );
    for bad in ["../a.md", "/v1/uploads/att-1.md", "a.md?root=x", ""] {
        assert!(workspace_target(bad).is_err(), "{bad}");
    }
}

#[test]
fn probe_route_matches_the_contract() {
    assert_eq!(
        super::ROUTE_MEDIA_PROBE,
        fw_contract::media::ROUTE_MEDIA_PROBE
    );
}
