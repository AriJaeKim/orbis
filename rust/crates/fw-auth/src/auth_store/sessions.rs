use super::*;
pub enum AuthResult<T> {
    Granted(T),
    Denied,
    Locked,
}
pub fn login(
    root: &Path,
    environment: RuntimeEnvironment,
    source: &str,
    now: u64,
    username: &str,
    password: &str,
    stay_logged_in: bool,
) -> io::Result<AuthResult<String>> {
    issue(
        root,
        environment,
        source,
        now,
        username,
        password,
        Some(stay_logged_in),
    )
}

/// None selects a peer-only session. Browser sessions never match peer requests.
pub fn issue(
    root: &Path,
    environment: RuntimeEnvironment,
    source: &str,
    now: u64,
    username: &str,
    password: &str,
    browser: Option<bool>,
) -> io::Result<AuthResult<String>> {
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let source = digest(source);
    if s.remaining(source, now) > 0 {
        return Ok(AuthResult::Locked);
    }
    let valid = pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA512,
        PBKDF2_ITERATIONS,
        &s.salt,
        password.as_bytes(),
        &s.verifier,
    )
    .is_ok()
        & equal(&s.username, &digest(username)).is_ok();
    if !valid {
        let result = s.fail(source, now);
        tx.save()?;
        return Ok(result);
    }
    grant_session(tx, environment, source, now, browser)
}

pub(super) fn grant_session(
    mut tx: Transaction,
    environment: RuntimeEnvironment,
    source: Hash,
    now: u64,
    browser: Option<bool>,
) -> io::Result<AuthResult<String>> {
    let s = &mut tx.state;
    s.failures.retain(|f| f.source != source);
    let id = hex::encode(random::<SESSION_BYTES>()?);
    // A concurrent request may have touched a session after this request began.
    s.sessions
        .retain(|session| now < session.last || State::active(session, s.session_epoch, now)
            || peer_renewal::renewable(session, s.session_epoch, now));
    if s.sessions.len() >= MAX_SESSIONS {
        // An expired enrollment gives way before any session that still works.
        let expired = s.sessions.iter()
            .position(|session| now >= session.last && !State::active(session, s.session_epoch, now));
        s.sessions.remove(expired.unwrap_or(0));
    }
    s.sessions.push(Session {
        environment: Some(environment),
        digest: digest(&id),
        epoch: s.session_epoch,
        start: now,
        last: now,
        peer: browser.is_none(),
        peer_source: browser.is_none().then_some(source),
        peer_id: None,
        stay_logged_in: browser.unwrap_or(false),
    });
    tx.save()?;
    Ok(AuthResult::Granted(id))
}
pub fn recover(
    root: &Path,
    source: &str,
    now: u64,
    code: &str,
    password: &str,
) -> io::Result<AuthResult<Vec<String>>> {
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let source = digest(source);
    if s.remaining(source, now) > 0 {
        return Ok(AuthResult::Locked);
    }
    let mut code = code.replace(|c: char| c == '-' || c.is_whitespace(), "");
    code.make_ascii_lowercase();
    let valid = code.len() == CODE_BYTES * 2 && code.bytes().all(|b| b.is_ascii_hexdigit()) && {
        // Earlier phase-one stores hashed the displayed, grouped code.
        let grouped = display_code(&code);
        s.recovery.iter().fold(false, |found, (salt, expected)| {
            found
                | equal(expected, &recovery_hash(salt, &code)).is_ok()
                | equal(expected, &recovery_hash(salt, &grouped)).is_ok()
        })
    };
    if !valid {
        let result = s.fail(source, now);
        tx.save()?;
        return Ok(result);
    }
    super::owner::refresh_marker(&tx.dir)?;
    let codes = s.rotate(password)?;
    tx.save()?;
    Ok(AuthResult::Granted(codes))
}
pub fn session(
    root: &Path,
    environment: RuntimeEnvironment,
    source: &str,
    now: u64,
    id: Option<&str>,
    logout: bool,
) -> io::Result<(bool, u64)> {
    check_session(root, environment, source, now, id, logout, false)
}

pub fn check_session(
    root: &Path,
    environment: RuntimeEnvironment,
    source: &str,
    now: u64,
    id: Option<&str>,
    logout: bool,
    peer: bool,
) -> io::Result<(bool, u64)> {
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let remaining = s.remaining(digest(source), now);
    if let Some(id) = id {
        let hash = digest(id);
        if let Some(index) = s.session_index(environment, &hash, (!logout).then_some(now), peer) {
            // Legacy peer credentials must pair again. Never bind on first use.
            if peer && s.sessions[index].peer_source != Some(digest(source)) {
                return Ok((false, remaining));
            }
            if logout {
                s.sessions.remove(index);
            } else if now.saturating_sub(s.sessions[index].last) < SESSION_TOUCH_INTERVAL_SECS {
                return Ok((true, remaining));
            } else {
                s.sessions[index].last = now
            }
            tx.save()?;
            return Ok((!logout, remaining));
        }
    }
    Ok((false, remaining))
}
