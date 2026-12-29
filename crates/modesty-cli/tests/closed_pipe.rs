//! `modesty status | head -1` closes the pipe while Modesty still prints. That is how a pipe
//! ends, not a crash: no message, no core dump.

use std::process::{Command, Stdio};

/// What a shell reports for a program that SIGPIPE ended.
const READER_GONE: i32 = 141;

#[test]
fn a_reader_that_stops_early_ends_the_command_quietly() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], stdout: Stdio| {
        Command::new(env!("CARGO_BIN_EXE_modesty"))
            .args(["--data-dir", home.path().to_str().unwrap()])
            .args(args)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap()
    };

    for args in [&["personas"][..], &["audit", "--limit", "5"][..]] {
        let read_to_the_end = run(args, Stdio::piped());
        assert!(read_to_the_end.status.success(), "{args:?}");
        assert!(
            !read_to_the_end.stdout.is_empty(),
            "{args:?} prints nothing"
        );

        // The reading end is closed before the command starts, so its first line already fails.
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let cut_off = run(args, writer.into());
        assert_eq!(cut_off.status.code(), Some(READER_GONE), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&cut_off.stderr), "", "{args:?}");
    }
}
