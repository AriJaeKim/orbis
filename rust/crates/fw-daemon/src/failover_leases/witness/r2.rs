//! Cloudflare R2 witness store.
use super::*;

/// Cloudflare R2 through its S3 API. `If-Match` and `If-None-Match` do the CAS.
pub(super) struct R2 {
    pub(super) id: String,
    pub(super) base: Url,
    pub(super) key: String,
    pub(super) secret: Zeroizing<String>,
    pub(super) send: Box<Transport>,
}

impl R2 {
    pub(super) fn new(account: &str, bucket: &str, key: String, secret: String) -> Option<Self> {
        // Members may spell the same store differently and must still agree on its ID.
        let (account, bucket) = (&account.to_ascii_lowercase(), &bucket.to_ascii_lowercase());
        let ok = slug(account, b"") && slug(bucket, b"-") && slug(&key, b"") && header_safe(&secret);
        let base = format!("https://{account}.r2.cloudflarestorage.com/{bucket}/");
        Some(Self {
            id: store_id("r2", &[account, bucket]),
            base: ok.then(|| Url::parse(&base).ok())??,
            key,
            secret: Zeroizing::new(secret),
            send: Box::new(https),
        })
    }

    fn call(&self, method: &str, cluster: &str, when: Option<(&str, &str)>, body: &[u8]) -> Result<Reply> {
        let url = self.base.join(&format!("orbis-lease-{cluster}.json")).map_err(|_| WitnessError::InvalidReply)?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        let digest = hex::encode(Sha256::digest(body));
        let attempt = |now: DateTime<Utc>| {
            let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
            let mut headers = vec![
                ("host", url.host_str().unwrap_or_default()),
                ("x-amz-content-sha256", digest.as_str()),
                ("x-amz-date", stamp.as_str()),
            ];
            let auth = Zeroizing::new(sign_v4(&self.key, &self.secret, "auto", method, url.path(), &headers));
            // `https` writes Host itself.
            headers.remove(0);
            headers.push(("authorization", &auth));
            headers.extend(when);
            (self.send)(method, &url, &headers, body, deadline)
        };
        let now = Utc::now();
        let reply = attempt(now)?;
        // A wrong wall clock must not cost this node its vote. Lease timing never uses this date.
        match reply.date {
            Some(date) if reply.status == 403 && (date - now).abs() > MAX_SIGNING_SKEW => attempt(date),
            _ => Ok(reply),
        }
    }
}

// A wildcard or list would allow the PUT to replace a different version.
pub(super) fn strong_etag(tag: &str) -> bool {
    tag.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
        .is_some_and(|s| header_safe(s) && !s.contains('"'))
}

impl WitnessClient for R2 {
    fn id(&self) -> &str { &self.id }
    fn read(&self, cluster: &str) -> Result<Option<Record>> {
        let reply = self.call("GET", cluster, None, b"")?;
        match (reply.status, reply.etag) {
            (200, Some(tag)) if strong_etag(&tag) => Ok(Some(Record { tag, body: reply.body })),
            (200, _) => Err(WitnessError::InvalidReply),
            // A missing bucket is also 404. The swap then fails, so nobody is elected.
            (404, _) => Ok(None),
            (status, _) => Err(WitnessError::Refused(status)),
        }
    }
    fn swap(&self, cluster: &str, expected: Option<&str>, body: &[u8]) -> Result<bool> {
        if !expected.is_none_or(strong_etag) { return Err(WitnessError::InvalidReply); }
        let when = expected.map_or(("if-none-match", "*"), |tag| ("if-match", tag));
        match self.call("PUT", cluster, Some(when), body)?.status {
            200 => Ok(true),
            409 | 412 => Ok(false),
            status => Err(WitnessError::Refused(status)),
        }
    }
}

/// AWS Signature Version 4 for S3. `headers` are lowercase, sorted and include `x-amz-*`.
pub(super) fn sign_v4(key: &str, secret: &str, region: &str, method: &str, path: &str, headers: &Headers) -> String {
    let value = |name| headers.iter().find(|(k, _)| *k == name).map_or("", |(_, v)| *v);
    let stamp = value("x-amz-date");
    let day = &stamp[..stamp.len().min(8)];
    let names = headers.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let request = format!("{method}\n{path}\n\n{lines}\n{names}\n{}", value("x-amz-content-sha256"));
    let scope = format!("{day}/{region}/s3/aws4_request");
    let text = format!("AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}", hex::encode(Sha256::digest(request)));
    let mac = |key: &[u8], msg: &str| hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), msg.as_bytes());
    let mut signing = mac(Zeroizing::new(format!("AWS4{secret}")).as_bytes(), day);
    for part in [region, "s3", "aws4_request"] {
        signing = mac(signing.as_ref(), part);
    }
    let signature = hex::encode(mac(signing.as_ref(), &text));
    format!("AWS4-HMAC-SHA256 Credential={key}/{scope},SignedHeaders={names},Signature={signature}")
}
