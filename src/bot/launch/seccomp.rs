use std::io;

#[derive(Clone, Copy)]
pub(super) struct Filter(&'static [libc::sock_filter]);

impl Filter {
    pub(super) fn new() -> io::Result<Self> {
        PROGRAM.map(Self).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "Landlock ABI 1/2 nécessite seccomp sur une architecture prise en charge (x86_64 ou aarch64 little-endian).",
            )
        })
    }

    // Called after no_new_privs in the child, where only async-signal-safe work is allowed.
    pub(super) fn install(self) -> io::Result<()> {
        let program = libc::sock_fprog {
            len: self.0.len() as libc::c_ushort,
            filter: self.0.as_ptr().cast_mut(),
        };
        // SAFETY: the kernel copies the filter from the live program without modifying it.
        let result = unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                &program as *const libc::sock_fprog,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(all(
    target_endian = "little",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use native::PROGRAM;

#[cfg(not(all(
    target_endian = "little",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
const PROGRAM: Option<&[libc::sock_filter]> = None;

#[cfg(all(
    target_endian = "little",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod native {
    use libc::{
        BPF_ABS, BPF_ALU, BPF_AND, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W,
        SECCOMP_RET_ALLOW, SECCOMP_RET_ERRNO, seccomp_data, sock_filter,
    };
    use std::mem::offset_of;

    // Values of AUDIT_ARCH_* in the Linux UAPI (elf machine, 64-bit, little-endian).
    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xc000_00b7;

    const fn stmt(code: u32, k: u32) -> sock_filter {
        sock_filter {
            code: code as u16,
            jt: 0,
            jf: 0,
            k,
        }
    }

    const fn jump(op: u32, k: u32, jt: u8, jf: u8) -> sock_filter {
        sock_filter {
            code: (BPF_JMP | op | BPF_K) as u16,
            jt,
            jf,
            k,
        }
    }

    const fn load(offset: usize) -> sock_filter {
        stmt(BPF_LD | BPF_W | BPF_ABS, offset as u32)
    }

    const fn deny(errno: libc::c_int) -> sock_filter {
        stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | errno as u32)
    }

    const ARGS: usize = offset_of!(seccomp_data, args);

    pub(super) const PROGRAM: Option<&[sock_filter]> = Some(&[
        load(offset_of!(seccomp_data, arch)),
        jump(BPF_JEQ, AUDIT_ARCH, 1, 0),
        deny(libc::EPERM),
        load(offset_of!(seccomp_data, nr)),
        // x32 shares the audit architecture with x86_64, but has different syscall numbers.
        #[cfg(target_arch = "x86_64")]
        jump(libc::BPF_JGE, 0x4000_0000, 0, 1),
        #[cfg(target_arch = "x86_64")]
        deny(libc::ENOSYS),
        jump(BPF_JEQ, libc::SYS_truncate as u32, 0, 1),
        deny(libc::EPERM),
        // ENOSYS lets runtimes fall back to syscalls where the filter can inspect flags.
        jump(BPF_JEQ, libc::SYS_openat2 as u32, 1, 0),
        jump(BPF_JEQ, libc::SYS_io_uring_setup as u32, 0, 1),
        deny(libc::ENOSYS),
        #[cfg(target_arch = "x86_64")]
        jump(BPF_JEQ, libc::SYS_open as u32, 0, 2),
        #[cfg(target_arch = "x86_64")]
        load(ARGS + size_of::<u64>()),
        #[cfg(target_arch = "x86_64")]
        stmt(BPF_JMP | libc::BPF_JA, 3),
        jump(BPF_JEQ, libc::SYS_openat as u32, 1, 0),
        stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        load(ARGS + 2 * size_of::<u64>()),
        // Read the low 32 bits of the flags argument on the supported little-endian ABIs.
        stmt(
            BPF_ALU | BPF_AND | BPF_K,
            (libc::O_TRUNC | libc::O_ACCMODE) as u32,
        ),
        jump(BPF_JEQ, libc::O_TRUNC as u32, 0, 1),
        deny(libc::EPERM),
        stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    ]);
}
