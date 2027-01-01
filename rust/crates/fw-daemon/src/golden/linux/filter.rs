//! Native little-endian Linux ABIs only. Every branch either returns a policy
//! decision or falls through with the original syscall number in A.
use libc::*;
use std::mem::{offset_of, size_of};

#[cfg(target_arch = "x86_64")]
const NATIVE_ARCH: u32 = 0xc000003e; // AUDIT_ARCH_X86_64
#[cfg(target_arch = "aarch64")]
const NATIVE_ARCH: u32 = 0xc00000b7; // AUDIT_ARCH_AARCH64
const X32_BIT: u32 = 0x40000000;
const PROT_ARG: usize = 2;
const FLAGS_ARG: usize = 3;
const FD_ARG: usize = 4;

fn op(code: u32, k: u32, jt: u8, jf: u8) -> sock_filter {
    sock_filter {
        code: code as u16,
        k,
        jt,
        jf,
    }
}
fn load(offset: usize) -> sock_filter {
    op(BPF_LD | BPF_W | BPF_ABS, offset as u32, 0, 0)
}
fn arg(index: usize) -> sock_filter {
    load(offset_of!(seccomp_data, args) + index * size_of::<u64>())
}
fn equal(k: u32, yes: u8, no: u8) -> sock_filter {
    op(BPF_JMP | BPF_JEQ | BPF_K, k, yes, no)
}
fn any(mask: u32) -> sock_filter {
    op(BPF_JMP | BPF_JSET | BPF_K, mask, 0, 1)
}
fn ret(value: u32) -> sock_filter {
    op(BPF_RET | BPF_K, value, 0, 0)
}

#[allow(unsafe_code, reason = "installs the seccomp filter through prctl")]
pub(in crate::golden) fn install(probe: bool) -> bool {
    if !cfg!(all(target_pointer_width = "64", target_endian = "little")) {
        return false;
    }
    let deny = ret(if probe {
        SECCOMP_RET_ERRNO | EPERM as u32
    } else {
        SECCOMP_RET_KILL_PROCESS
    });
    let allow = ret(SECCOMP_RET_ALLOW);
    let mut code = vec![
        load(offset_of!(seccomp_data, arch)),
        equal(NATIVE_ARCH, 1, 0),
        ret(SECCOMP_RET_KILL_PROCESS),
        load(offset_of!(seccomp_data, nr)),
        any(X32_BIT),
        ret(SECCOMP_RET_KILL_PROCESS),
    ];
    for call in [
        SYS_brk,
        SYS_munmap,
        SYS_madvise,
        SYS_rt_sigreturn,
        SYS_exit,
        SYS_exit_group,
    ] {
        code.extend([equal(call as u32, 0, 1), allow]);
    }
    let mut rule = |nr: c_long, checks: &[sock_filter]| {
        code.push(equal(nr as u32, 0, checks.len() as u8));
        code.extend_from_slice(checks);
    };
    rule(
        SYS_read,
        &[arg(0), equal(STDIN_FILENO as u32, 1, 0), deny, allow],
    );
    rule(
        SYS_write,
        &[
            arg(0),
            equal(STDOUT_FILENO as u32, 2, 0),
            equal(super::CONTROL as u32, 1, 0),
            deny,
            allow,
        ],
    );
    rule(
        SYS_mprotect,
        &[arg(PROT_ARG), any(PROT_EXEC as u32), deny, allow],
    );
    rule(
        SYS_mmap,
        &[
            arg(PROT_ARG),
            any(PROT_EXEC as u32),
            deny,
            arg(FLAGS_ARG),
            equal((MAP_PRIVATE | MAP_ANONYMOUS) as u32, 1, 0),
            deny,
            arg(FD_ARG),
            equal(u32::MAX, 1, 0),
            deny,
            allow,
        ],
    );
    code.push(deny);
    let program = sock_fprog {
        len: code.len() as u16,
        filter: code.as_mut_ptr(),
    };
    // SAFETY: kernel copies the complete immutable instruction buffer before return.
    unsafe {
        prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
            && syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0, &program) == 0
    }
}

#[allow(unsafe_code, reason = "makes a raw syscall the filter must deny")]
pub(super) fn challenge() -> bool {
    fn denied(rc: c_long) -> bool {
        rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
    }
    // SAFETY: no case input. Probe calls must be denied before dispatch. No
    // connect/send; the clone challenge uses mutually exclusive flags.
    unsafe {
        denied(syscall(
            SYS_openat,
            AT_FDCWD,
            c"/proc/self/exe".as_ptr(),
            O_RDONLY,
        )) && denied(syscall(SYS_socket, AF_INET, SOCK_STREAM, 0))
            && denied(syscall(SYS_clone, CLONE_THREAD | CLONE_NEWPID, 0, 0, 0, 0))
    }
}
