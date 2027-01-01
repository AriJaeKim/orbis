//! Single-use Linux worker. Only the probe may observe EPERM. The case filter
//! terminates the process even if native code would otherwise catch a denial.
use super::{
    HELD, Result, UNAVAILABLE, canonical,
    limits::*,
    provenance::{Install, handshake},
    rank::{self, Output},
    runner::Request,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

pub(super) mod filter;
const CONTROL: i32 = 3;
const PROBE: &str = "--probe";
const CASE: &str = "--case";
use super::worker::{self, DONE};
const POLL_INTERVAL: Duration = Duration::from_millis(1);
const PIPE_CHUNK_BYTES: usize = 4096;

fn confined_case(input: &mut File, output: &mut File) -> Result<()> {
    let mut bytes = Vec::with_capacity(MAX_GOLDEN_BODY_BYTES + 1);
    input
        .take(MAX_GOLDEN_BODY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| HELD)?;
    let mut v = canonical::parse(&bytes, MAX_GOLDEN_BODY_BYTES)?;
    let obj = v.as_object_mut().ok_or(HELD)?;
    let params = rank::params(&canonical::encode(&obj.remove("params").ok_or(HELD)?)?)?;
    let features = obj.remove("inputs").ok_or(HELD)?;
    let inputs = canonical::sealed(&canonical::encode(&features)?, MAX_CASE_BYTES)?;
    rank::inputs(&inputs)?;
    // Ranking is independent of the virtual clock and RNG. Still require both.
    for field in ["seed", "virtual_start_ms"] {
        obj.remove(field).and_then(|x| x.as_u64()).ok_or(HELD)?;
    }
    if !obj.is_empty() {
        return Err(HELD);
    }
    let bytes = canonical::encode(&rank::run(&inputs, &params))?;
    if bytes.len() > MAX_WORKER_OUTPUT_BYTES {
        return Err(HELD);
    }
    output.write_all(&bytes).map_err(|_| HELD)?;
    Ok(())
}

#[allow(unsafe_code, reason = "prepares the disposable child through libc and rlimits")]
pub fn child() -> ExitCode {
    let probe = match std::env::args().nth(1).as_deref() {
        Some(PROBE) => true,
        Some(CASE) => false,
        _ => return ExitCode::FAILURE,
    };
    // Initialize lazy hash seeds and serialization before losing getrandom.
    let _ = canonical::parse(br#"{"ready":true}"#, MAX_CASE_BYTES);
    // SAFETY: _exit takes an integer and has no preconditions. It ends this disposable child
    // without unwinding or running exit handlers.
    std::panic::set_hook(Box::new(|_| unsafe { libc::_exit(libc::EXIT_FAILURE) }));
    // SAFETY: this is a single-threaded disposable binary; only the inherited
    // input, output and dedicated control pipe survive bootstrap.
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0) != 0
            || libc::syscall(libc::SYS_close_range, CONTROL + 1, u32::MAX, 0) != 0
        {
            return ExitCode::FAILURE;
        }
        if libc::fcntl(CONTROL, libc::F_GETFD) < 0 {
            return ExitCode::FAILURE;
        }
        libc::close(libc::STDERR_FILENO);
        let mut control = File::from_raw_fd(CONTROL);
        // Keep all descriptors alive until _exit, even on parse or write failure.
        let mut input = File::from_raw_fd(libc::STDIN_FILENO);
        let mut output = File::from_raw_fd(libc::STDOUT_FILENO);
        let ok = filter::install(probe)
            && control.write_all(handshake()).is_ok()
            && if probe {
                filter::challenge() && worker::deny_effect(&mut control).is_err()
            } else {
                confined_case(&mut input, &mut output).is_ok()
            }
            && control.write_all(&[DONE]).is_ok();
        libc::_exit(if ok {
            libc::EXIT_SUCCESS
        } else {
            libc::EXIT_FAILURE
        })
    }
}

// A sealed, measured image prevents a path replacement between hash and exec.
#[allow(unsafe_code, reason = "creates and seals a memfd through libc")]
fn pin(image: &[u8]) -> io::Result<File> {
    // SAFETY: memfd_create returns a new descriptor or -1.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_memfd_create,
            c"orbis-worker".as_ptr(),
            libc::MFD_ALLOW_SEALING | libc::MFD_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a new, nonnegative memfd descriptor that nothing else owns, so File closes
    // it exactly once.
    let mut file = unsafe { File::from_raw_fd(fd as i32) };
    file.write_all(image)?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: file owns the live descriptor and F_ADD_SEALS takes an integer, not a pointer.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[allow(unsafe_code, reason = "changes descriptor flags through fcntl")]
fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    // SAFETY: descriptor belongs to a live pipe; only the parent end is changed.
    if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(HELD);
    }
    Ok(())
}

fn drain(pipe: &mut impl Read, buffer: &mut Vec<u8>, limit: usize) -> Result<bool> {
    let mut chunk = [0; PIPE_CHUNK_BYTES];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => return Ok(true),
            Ok(n) if buffer.len() + n <= limit => buffer.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            _ => return Err(HELD),
        }
    }
}

#[allow(unsafe_code, reason = "wires the control pipe before exec through libc")]
pub fn invoke(
    install: &Install,
    req: Option<&Request<'_>>,
    stop: Instant,
) -> Result<Option<Output>> {
    if Instant::now() >= stop || canonical::hash(&install.image) != install.build.worker {
        return Err(HELD);
    }
    let payload = req.map(canonical::encode).transpose()?.unwrap_or_default();
    if payload.len() > MAX_GOLDEN_BODY_BYTES {
        return Err(HELD);
    }
    let (monitor, channel) = io::pipe().map_err(|_| UNAVAILABLE)?;
    let image = pin(&install.image).map_err(|_| UNAVAILABLE)?;
    let control_fd = channel.as_raw_fd();
    let executable = image.as_raw_fd();
    let mut cmd = Command::new(format!("/proc/self/fd/{executable}"));
    cmd.env_clear()
        .arg(if req.is_some() { CASE } else { PROBE })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: dup2/fcntl are async-signal-safe. Preserve the executable FD
    // until exec, routing control via an otherwise unused descriptor.
    unsafe {
        cmd.pre_exec(move || {
            if executable == CONTROL
                || libc::dup2(control_fd, CONTROL) < 0
                || libc::fcntl(CONTROL, libc::F_SETFD, 0) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    if Instant::now() >= stop {
        return Err(HELD);
    }
    let mut child = cmd.spawn().map_err(|_| UNAVAILABLE)?;
    drop(channel);
    supervise(&mut child, monitor, req.is_none(), &payload, stop)
}

pub(super) fn supervise(
    child: &mut std::process::Child,
    mut monitor: io::PipeReader,
    probe: bool,
    payload: &[u8],
    stop: Instant,
) -> Result<Option<Output>> {
    let result = (|| {
        let mut input = child.stdin.take();
        let mut output = child.stdout.take().ok_or(HELD)?;
        nonblocking(input.as_ref().ok_or(HELD)?)?;
        nonblocking(&output)?;
        nonblocking(&monitor)?;
        let mut sent = 0;
        let mut control = Vec::new();
        let mut data = Vec::new();
        // The disposable probe must demonstrate that even a caught denial is
        // observable. Case workers have no probe phase or denial exemptions.
        let mut identity = handshake().to_vec();
        if probe {
            identity.push(worker::VIOLATION);
        }
        let ready = identity.as_slice();
        let max_control_bytes = ready.len() + size_of::<u8>();
        loop {
            if Instant::now() >= stop {
                return Err(HELD);
            }
            let closed = drain(&mut monitor, &mut control, max_control_bytes)?;
            // An invalid or missing frame ends this invocation and the entire run.
            if worker::monitor(ready, &control, closed)?
                && let Some(pipe) = input.as_mut()
            {
                if sent < payload.len() {
                    match pipe.write(&payload[sent..]) {
                        Ok(0) => return Err(HELD),
                        Ok(n) => sent += n,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                        _ => return Err(HELD),
                    }
                }
                if sent == payload.len() {
                    input.take();
                }
            }
            let eof = drain(&mut output, &mut data, MAX_WORKER_OUTPUT_BYTES)?;
            if let Some(status) = child.try_wait().map_err(|_| HELD)? {
                if !status.success() {
                    return Err(HELD);
                }
                if closed && eof {
                    break;
                }
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        if probe {
            return if data.is_empty() { Ok(None) } else { Err(HELD) };
        }
        if sent != payload.len() {
            return Err(HELD);
        }
        canonical::sealed(&data, MAX_WORKER_OUTPUT_BYTES)
            .map(Some)
            .map_err(|_| HELD)
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    child.wait().map_err(|_| HELD)?;
    result
}
