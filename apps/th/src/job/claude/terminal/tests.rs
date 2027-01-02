use super::*;

#[test]
fn prompts_are_single_literal_lines() {
    for invalid in [
        "",
        "  ",
        " /login",
        "!pwd",
        " \u{200b}/help",
        "x\\",
        "a\rb",
        "a\nb",
        "\0",
        "\t",
        "\u{1b}[200~",
        "\u{7f}",
        "\u{85}",
        "x\u{2028}y",
        "\u{2029}",
        "a\u{202e}b",
    ] {
        assert!(!valid_prompt(invalid));
    }
    assert!(valid_prompt("What's 4/2? 请按 \"原价\" 核对!"));
    assert!(valid_prompt(&"测".repeat(400)));
    assert!(!valid_prompt(&"测".repeat(401)));
}

fn fixture(script: &str) -> Terminal {
    // The child checks bytes independently and returns only an exit status.
    // A real PTY is required. It never opens a vendor, a file or a network.
    let mut cmd = Command::new("python3");
    cmd.args(["-IB", "-c"]).arg(format!(
        r"
import os, signal, select, sys, termios, time, tty
signal.alarm(10)
def expect(data):
    for byte in data:
        if os.read(0, 1) != bytes([byte]):
            sys.exit(2)
def quiet():
    if select.select([0], [], [], .5)[0]:
        sys.exit(3)
assert os.getpid() == os.getpgrp()
assert all(os.isatty(fd) and os.get_terminal_size(fd) == (176, 57) for fd in range(3))
{script}
"
    ));
    Terminal::start(&mut cmd).unwrap()
}

fn wait_for(terminal: &mut Terminal, mut done: impl FnMut(&mut Terminal) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(terminal) {
        assert!(Instant::now() < deadline, "PTY fixture timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

fn raw(script: &str) -> Terminal {
    let mut terminal = fixture(&format!("tty.setraw(0)\n{script}"));
    wait_for(&mut terminal, |t| t.ready().is_ok());
    terminal
}

fn success(t: &mut Terminal) {
    t.close().unwrap();
    assert!(!t.alive().unwrap());
    assert!(t.child.try_wait().unwrap().unwrap().success());
    t.close().unwrap();
}

#[test]
fn exact_input_stop_and_explicit_correction_use_one_terminal() {
    let mut t = raw(r"
for _ in range(128):
    os.write(2, b'x' * 4096)
expect('费用?'.encode())
expect(b'\r\x1b')
expect(b'next\r')
expect(b'\x03\x03')
");
    assert!(t.send("!pwd", || panic!()).is_err());
    t.send("费用?", || Ok(())).unwrap();
    t.interrupt(1).unwrap();
    assert!(t.interrupt(1).is_err());
    t.send("next", || Ok(())).unwrap();
    assert!(t.interrupt(1).is_err());
    success(&mut t);
}

#[test]
fn stop_is_once_per_verified_turn_even_after_native_input() {
    let mut t = raw(r"expect(b'\x1b\x1b\x03')");
    assert!(t.interrupt(0).is_err());
    t.interrupt(1).unwrap();
    assert!(t.interrupt(1).is_err());
    t.interrupt(2).unwrap();
    assert!(t.interrupt(1).is_err());
    success(&mut t);
}

#[test]
fn failed_recheck_never_submits_or_replays_the_draft() {
    let mut t = raw("expect(b'draft')\nquiet()");
    let error = t
        .send("draft", || Err(Error::new(4, "REVOKED", "Revoked.")))
        .unwrap_err();
    assert_eq!(error.code, "REVOKED");
    assert!(t.send("retry", || panic!()).is_err());
    assert!(t.interrupt(1).is_err());
    wait_for(&mut t, |t| !t.alive().unwrap());
    success(&mut t);
}

#[test]
fn cooked_prompt_gets_no_input_or_approval() {
    let mut t = fixture("os.write(1, b'Enter to approve')\nquiet()");
    assert!(t.send("yes", || panic!()).is_err());
    assert!(t.interrupt(1).is_err());
    wait_for(&mut t, |t| !t.alive().unwrap());
    success(&mut t);
}

#[test]
fn a_changed_terminal_blocks_return_after_staging() {
    let mut t = raw(
        "expect(b'draft')\nmode = termios.tcgetattr(0)\nmode[3] |= termios.ECHO\ntermios.tcsetattr(0, termios.TCSANOW, mode)\nquiet()",
    );
    assert!(t.send("draft", || Ok(())).is_err());
    wait_for(&mut t, |t| !t.alive().unwrap());
    success(&mut t);
}

#[test]
fn caller_retaining_command_does_not_keep_the_slave_open() {
    let mut command = Command::new("/usr/bin/true");
    let mut t = Terminal::start(&mut command).unwrap();
    wait_for(&mut t, |t| t.reader.as_ref().unwrap().is_finished());
    success(&mut t);
    drop(command);
}

#[test]
fn failed_spawn_releases_the_reader_and_redacts_the_command() {
    // Reject before exec. Some emulators can start a loader successfully
    // and report an invalid executable path only through the child exit.
    let mut command = Command::new("private-canary\0invalid");
    let error = Terminal::start(&mut command).err().unwrap();
    assert_eq!(error.code, "JOB_TERMINAL_UNAVAILABLE");
    assert!(!error.response().to_string().contains("private-canary"));
}

#[test]
fn drop_reaps_a_stubborn_process_without_a_second_submission() {
    let mut t =
        fixture("signal.signal(signal.SIGTERM, signal.SIG_IGN)\ntty.setraw(0)\ntime.sleep(8)");
    wait_for(&mut t, |t| t.ready().is_ok());
    let group = t.group();
    let before = Instant::now();
    drop(t);
    assert!(before.elapsed() < Duration::from_secs(5));
    assert_eq!(test_kill_process_group(group), Err(Errno::SRCH));
}
