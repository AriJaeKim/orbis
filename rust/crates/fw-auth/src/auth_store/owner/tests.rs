use super::*;
use RuntimeEnvironment::{Production, Staging};
use std::sync::atomic::{AtomicUsize, Ordering};

const ORIGIN: &str = "http://127.0.0.1:39180";
const USER: &str = "owner";
const PASS: &str = "typed in the dialog";
const NOW: u64 = 1_000;

/// Stands in for the operating system. Only tests can build one.
struct Typed {
    username: &'static str,
    calls: AtomicUsize,
    during: Box<dyn Fn() + Send + Sync>,
}
fn typed() -> Typed {
    Typed { username: USER, calls: AtomicUsize::new(0), during: Box::new(|| {}) }
}
impl OwnerVerifier for Typed {
    fn confirm(&self, _: &ConfirmRequest<'_>) -> Result<VerifiedOwner, ConfirmError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        (self.during)();
        Ok(VerifiedOwner {
            principal: [7; DIGEST_BYTES],
            username: self.username.into(),
            password: Zeroizing::new(PASS.into()),
        })
    }
}
fn root() -> PathBuf {
    storage::tests::temp_root("owner-enrollment")
}
fn arm(gate: &LocalOwnerGate, root: &Path) -> Zeroizing<String> {
    gate.confirm_init(&typed(), root, Production, ORIGIN).unwrap()
}
fn binding<'a>(root: &'a Path, code: &'a str) -> InitBinding<'a> {
    InitBinding {
        root,
        environment: Production,
        origin: ORIGIN,
        username: USER,
        password: PASS,
        confirmation_code: code,
    }
}
fn log_in(root: &Path, password: &str) -> Hash {
    match login(root, Production, "a", NOW, USER, password, false).unwrap() {
        AuthResult::Granted(id) => digest(&id),
        _ => panic!("login refused"),
    }
}
fn owner(root: &Path, session: Hash) -> Option<OwnerSession> {
    checked_owner(root, Production, session, NOW).unwrap()
}

#[test]
fn a_confirmed_setup_enrolls_the_owner_once() {
    let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
    let code = arm(&gate, &root);
    assert!(code.len() == 32 && code.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert!(!enabled(&root).unwrap());
    assert_eq!(init_confirmed(&gate, binding(&root, &code)).unwrap().len(), CODE_COUNT);

    let session = log_in(&root, PASS);
    let proof = owner(&root, session).unwrap();
    assert!(proof.covers(&session, Production));
    assert!(!proof.covers(&session, Staging) && !proof.covers(&[0; 32], Production));
    assert!(proof.still_valid(&root, NOW));
    assert!(!proof.still_valid(&root, NOW + IDLE_SECS));
    assert!(checked_owner(&root, Staging, session, NOW).unwrap().is_none());
    assert_eq!(init_confirmed(&gate, binding(&root, &code)), Err(InitError::AlreadyEnabled));
}

#[test]
fn every_bound_field_must_match_and_a_wrong_try_spends_the_grant() {
    let other = root();
    type Change = for<'a> fn(&mut InitBinding<'a>, &'a Path);
    let changes: [(&str, Change); 6] = [
        ("root", |b, other| b.root = other),
        ("environment", |b, _| b.environment = Staging),
        ("origin", |b, _| b.origin = "http://localhost:39180"),
        ("username", |b, _| b.username = "owner "),
        ("password", |b, _| b.password = "typed in the dialog "),
        ("code", |b, _| b.confirmation_code = "00000000000000000000000000000000"),
    ];
    create_directory(&other).unwrap();
    for (name, change) in changes {
        let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
        let code = arm(&gate, &root);
        let mut wrong = binding(&root, &code);
        change(&mut wrong, &other);
        assert_eq!(init_confirmed(&gate, wrong), Err(InitError::Denied), "{name}");
        assert_eq!(init_confirmed(&gate, binding(&root, &code)), Err(InitError::Denied), "{name}: spent");
        assert!(!enabled(&root).unwrap() && !enabled(&other).unwrap(), "{name}");
        assert!(!directory(&root).join(KEY).exists(), "{name}: no account material");
    }
}

#[test]
fn grants_expire_and_do_not_outlive_their_daemon_or_a_newer_grant() {
    let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
    let code = arm(&gate, &root);
    let late = || Instant::now() + CONFIRMATION_TTL;
    assert_eq!(init_confirmed_at(&gate, binding(&root, &code), late), Err(InitError::Denied));

    let old = arm(&gate, &root);
    let new = arm(&gate, &root);
    assert_ne!(*old, *new);
    assert_eq!(init_confirmed(&gate, binding(&root, &old)), Err(InitError::Denied));

    let code = arm(&gate, &root);
    let restarted = LocalOwnerGate::new().unwrap();
    assert_eq!(init_confirmed(&restarted, binding(&root, &code)), Err(InitError::Denied));
    gate.cancel();
    assert_eq!(init_confirmed(&gate, binding(&root, &code)), Err(InitError::Denied));
}

#[test]
fn an_auth_change_after_the_confirmation_invalidates_it() {
    let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
    let code = arm(&gate, &root);
    init(&root, USER, PASS).unwrap();
    disable(&root).unwrap();
    assert_eq!(init_confirmed(&gate, binding(&root, &code)), Err(InitError::Denied));

    let code = arm(&gate, &root);
    fs::remove_file(directory(&root).join(MARKER)).unwrap();
    assert_eq!(init_confirmed(&gate, binding(&root, &code)), Err(InitError::Denied));
    assert!(!enabled(&root).unwrap());
}

#[test]
fn failures_are_limited_and_create_nothing() {
    let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
    let bogus = "0123456789abcdef0123456789abcdef";
    for _ in 0..MAX_FAILURES_PER_WINDOW {
        assert_eq!(init_confirmed(&gate, binding(&root, bogus)), Err(InitError::Denied));
    }
    assert_eq!(init_confirmed(&gate, binding(&root, bogus)), Err(InitError::Limited));
    assert!(!directory(&root).exists());
}

#[test]
fn only_one_of_two_racing_setups_wins() {
    let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
    let code = arm(&gate, &root);
    let results = std::thread::scope(|s| {
        [(); 2].map(|()| s.spawn(|| init_confirmed(&gate, binding(&root, &code)))).map(|t| t.join().unwrap())
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results.contains(&Err(InitError::AlreadyEnabled)));
}

#[test]
fn unconfirmed_owners_and_ordinary_rotations_have_no_authority() {
    let root = root();
    init(&root, USER, PASS).unwrap();
    assert!(owner(&root, log_in(&root, PASS)).is_none(), "terminal setup");

    let confirm = || {
        rekey_confirmed(&typed(), &root, Production, ORIGIN).unwrap();
        let session = log_in(&root, PASS);
        assert!(owner(&root, session).is_some());
        session
    };
    let session = confirm();
    let codes = reset_password(&root, "reset").unwrap();
    assert!(owner(&root, session).is_none(), "the old session ended");
    assert!(owner(&root, log_in(&root, "reset")).is_none(), "password reset");
    assert!(matches!(recover(&root, "a", NOW, &codes[0], "recovered").unwrap(), AuthResult::Granted(_)));
    assert!(owner(&root, log_in(&root, "recovered")).is_none(), "recovery");
    confirm();
    disable(&root).unwrap();
    assert!(owner(&root, session).is_none(), "login off");
}

#[test]
fn enrollment_from_another_version_or_epoch_is_ignored() {
    let root = root();
    init(&root, USER, PASS).unwrap();
    for change in [
        (|o| o.version += 1) as fn(&mut OwnerEnrollment),
        |o| o.session_epoch += 1,
        |o| o.environment = Staging,
    ] {
        rekey_confirmed(&typed(), &root, Production, ORIGIN).unwrap();
        let session = log_in(&root, PASS);
        let mut tx = Transaction::load(&root).unwrap();
        change(tx.state.owner_enrollment.as_mut().unwrap());
        tx.save().unwrap();
        drop(tx);
        assert!(owner(&root, session).is_none());
    }
    fs::write(directory(&root).join(STORE), b"damaged").unwrap();
    assert!(checked_owner(&root, Production, [0; 32], NOW).is_err());
}

#[test]
fn a_rekey_revokes_what_existed_and_refuses_a_concurrent_change() {
    let root = root();
    let old_codes = init(&root, USER, "old").unwrap();
    let session = match login(&root, Production, "a", NOW, USER, "old", false).unwrap() {
        AuthResult::Granted(id) => id,
        _ => panic!("login refused"),
    };
    let pairing = pairing_code(&root, Production, NOW, &session).unwrap().unwrap();
    rekey_confirmed(&typed(), &root, Production, ORIGIN).unwrap();
    assert!(!super::session(&root, Production, "a", NOW, Some(&session), false).unwrap().0);
    assert!(matches!(redeem_pairing(&root, Production, "b", || NOW, &pairing).unwrap(), AuthResult::Denied));
    assert!(matches!(recover(&root, "c", NOW, &old_codes[0], "x").unwrap(), AuthResult::Denied));

    let racing = root.clone();
    let verifier = Typed {
        during: Box::new(move || drop(reset_password(&racing, "someone else").unwrap())),
        ..typed()
    };
    assert_eq!(rekey_confirmed(&verifier, &root, Production, ORIGIN), Err(InitError::Denied));
    assert!(owner(&root, log_in(&root, "someone else")).is_none());
}

#[test]
fn a_missing_verifier_or_a_bad_account_confirms_nothing() {
    let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
    let refused = gate.confirm_init(platform_verifier(), &root, Production, ORIGIN);
    assert_eq!(refused.map(|_| ()), Err(InitError::Unavailable));
    let bad = Typed { username: "two\nlines", ..typed() };
    assert_eq!(gate.confirm_init(&bad, &root, Production, ORIGIN).map(|_| ()), Err(InitError::Invalid));
    assert!(!directory(&root).exists());

    init(&root, USER, PASS).unwrap();
    let verifier = typed();
    let enabled = gate.confirm_init(&verifier, &root, Production, ORIGIN);
    assert_eq!(enabled.map(|_| ()), Err(InitError::AlreadyEnabled));
    assert_eq!(verifier.calls.load(Ordering::Relaxed), 0, "nobody is asked");
    let rekey = rekey_confirmed(platform_verifier(), &root, Production, ORIGIN);
    assert_eq!(rekey, Err(InitError::Unavailable));
    assert!(owner(&root, log_in(&root, PASS)).is_none());
}

#[test]
fn an_installation_mac_depends_on_the_installation_purpose_and_message() {
    let made = || {
        let (root, gate) = (root(), LocalOwnerGate::new().unwrap());
        let code = arm(&gate, &root);
        init_confirmed(&gate, binding(&root, &code)).unwrap();
        root
    };
    let (one, two) = (made(), made());
    let mac = |root: &Path, purpose: &[u8], message: &[u8]| installation_mac(root, purpose, message).unwrap();
    let first = mac(&one, b"purpose", b"message");
    assert_eq!(first, mac(&one, b"purpose", b"message"));
    for other in [mac(&two, b"purpose", b"message"), mac(&one, b"other", b"message"), mac(&one, b"purpose", b"other")] {
        assert_ne!(first, other);
    }
    assert!(installation_mac(&root(), b"purpose", b"message").is_err(), "no login, no secret");
}
