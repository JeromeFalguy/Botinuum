use super::Ruleset;
use std::{env, fs, io, process::Command};

const CHILD_ABI: &str = "BOTINUUM_TEST_LEGACY_RULESET_CHILD";

#[test]
fn legacy_rulesets_protect_control_and_preserve_work() {
    if let Ok(abi) = env::var(CHILD_ABI) {
        check_legacy_permissions(abi.parse().unwrap());
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let control = temp.path().join("control.txt");
    fs::create_dir(&work).unwrap();
    fs::create_dir(work.join("tmp")).unwrap();
    fs::write(&control, "protected data").unwrap();
    let writable = [work.clone()];
    let detected = match Ruleset::new(&writable) {
        Ok(ruleset) => ruleset.abi,
        Err(error) if env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none() => {
            eprintln!("Landlock indisponible : {error}");
            return;
        }
        Err(error) => panic!("Landlock requis : {error}"),
    };
    if let Err(error) = super::seccomp::Filter::new() {
        eprintln!("{error}");
        return;
    }

    for abi in 1..=detected.min(2) {
        let ruleset = Ruleset::for_abi(&writable, abi).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .current_dir(&work)
            .env(CHILD_ABI, abi.to_string())
            .args([
                "--exact",
                &format!("{module}::legacy_rulesets_protect_control_and_preserve_work"),
                "--nocapture",
            ]);
        ruleset.apply_on_exec(&mut command);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "ABI {abi}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(&control).unwrap(), "protected data");
        assert_eq!(fs::read_to_string(work.join("scratch")).unwrap(), "abc");
        fs::remove_file(work.join("scratch")).unwrap();
    }
}

fn check_legacy_permissions(abi: u8) {
    let control = c"../control.txt".as_ptr();
    let read_only_truncate = libc::O_RDONLY | libc::O_TRUNC;
    // SAFETY: the C paths are terminated, and flags never request file creation.
    unsafe {
        assert_denied(libc::truncate(control, 0).into(), libc::EPERM);
        assert_denied(
            libc::syscall(
                libc::SYS_openat,
                libc::AT_FDCWD,
                control,
                read_only_truncate,
            ),
            libc::EPERM,
        );
        #[cfg(target_arch = "x86_64")]
        assert_denied(
            libc::syscall(libc::SYS_open, control, read_only_truncate),
            libc::EPERM,
        );
        // Invalid arguments let the test verify ENOSYS without requesting resources.
        assert_denied(
            libc::syscall(
                libc::SYS_openat2,
                libc::AT_FDCWD,
                control,
                std::ptr::null::<u8>(),
                0usize,
            ),
            libc::ENOSYS,
        );
        assert_denied(
            libc::syscall(libc::SYS_io_uring_setup, 0u32, std::ptr::null::<u8>()),
            libc::ENOSYS,
        );
    }

    fs::write("scratch", "initial").unwrap();
    fs::write("scratch", "abcdef").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open("scratch")
        .unwrap()
        .set_len(3)
        .unwrap();
    fs::rename("scratch", "tmp-scratch").unwrap();
    fs::rename("tmp-scratch", "scratch").unwrap();
    fs::write("tmp/move", "data").unwrap();
    let moved = fs::rename("tmp/move", "moved");
    if abi == 1 {
        assert_eq!(moved.unwrap_err().raw_os_error(), Some(libc::EXDEV));
    } else {
        moved.unwrap();
    }

    let db = rusqlite::Connection::open("working.sqlite").unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS items (id INTEGER);
         INSERT INTO items VALUES (1), (2);
         DELETE FROM items WHERE id = 1;
         VACUUM;",
    )
    .unwrap();
}

fn assert_denied(result: libc::c_long, errno: libc::c_int) {
    assert_eq!(result, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(errno));
}
