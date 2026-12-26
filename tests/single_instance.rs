use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc;
use std::time::Duration;

use lumeter::instance::{
    Claim, LOCK_FILE, Message, SOCKET_FILE, Stopped, claim, quit_running, show_running,
};
use tempfile::TempDir;

fn first(dir: &std::path::Path) -> lumeter::instance::Instance {
    match claim(dir).expect("claim") {
        Claim::First(instance) => instance,
        Claim::Running => panic!("expected to be the first instance"),
    }
}

#[test]
fn the_first_claim_holds_the_lock_and_a_second_sees_it_running() {
    let home = TempDir::new().unwrap();
    let held = first(home.path());

    assert!(matches!(claim(home.path()).unwrap(), Claim::Running));
    assert!(home.path().join(LOCK_FILE).exists());

    drop(held);
    assert!(matches!(claim(home.path()).unwrap(), Claim::First(_)));
}

#[test]
fn the_socket_is_private_to_the_user() {
    let home = TempDir::new().unwrap();
    let instance = first(home.path());

    let mode = fs::metadata(instance.socket())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(instance.socket(), home.path().join(SOCKET_FILE));
}

#[test]
fn a_second_launch_sends_show_to_the_running_app() {
    let home = TempDir::new().unwrap();
    let instance = first(home.path());
    let (shown, seen) = mpsc::channel();
    instance
        .serve(move |message| {
            if message == Message::Show {
                let _ = shown.send(());
            }
        })
        .unwrap();

    assert!(matches!(claim(home.path()).unwrap(), Claim::Running));
    show_running(home.path()).unwrap();
    seen.recv_timeout(Duration::from_secs(2))
        .expect("show arrives");

    show_running(home.path()).unwrap();
    seen.recv_timeout(Duration::from_secs(2))
        .expect("a second show arrives");
}

#[test]
fn other_messages_do_not_open_the_window() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let home = TempDir::new().unwrap();
    let instance = first(home.path());
    let socket = instance.socket().to_path_buf();
    let (shown, seen) = mpsc::channel();
    instance
        .serve(move |message| {
            if message == Message::Show {
                let _ = shown.send(());
            }
        })
        .unwrap();

    UnixStream::connect(&socket)
        .unwrap()
        .write_all(b"hello\n")
        .unwrap();
    assert!(seen.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn a_socket_left_by_a_crash_is_replaced() {
    let home = TempDir::new().unwrap();
    fs::write(home.path().join(SOCKET_FILE), b"stale").unwrap();

    let instance = first(home.path());
    let (shown, seen) = mpsc::channel();
    instance
        .serve(move |message| {
            if message == Message::Show {
                let _ = shown.send(());
            }
        })
        .unwrap();

    show_running(home.path()).unwrap();
    seen.recv_timeout(Duration::from_secs(2))
        .expect("show arrives");
}

#[test]
fn show_gives_up_when_nothing_listens() {
    let home = TempDir::new().unwrap();
    assert!(show_running(home.path()).is_err());
}

#[test]
fn quit_asks_the_running_app_to_stop_and_waits_until_it_has() {
    let home = TempDir::new().unwrap();
    let instance = first(home.path());
    let (asked, quit_seen) = mpsc::channel();
    instance
        .serve(move |message| {
            let _ = asked.send(message);
        })
        .unwrap();
    let app = std::thread::spawn(move || {
        let message = quit_seen.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(instance);
        message
    });

    let stopped = quit_running(home.path(), Duration::from_secs(5)).unwrap();

    assert_eq!(stopped, Stopped::Quit);
    assert_eq!(app.join().unwrap(), Message::Quit);
    assert!(matches!(claim(home.path()).unwrap(), Claim::First(_)));
}

#[test]
fn quit_does_nothing_when_no_app_runs() {
    let home = TempDir::new().unwrap();

    let stopped = quit_running(home.path(), Duration::from_secs(1)).unwrap();

    assert_eq!(stopped, Stopped::NotRunning);
    assert!(!home.path().join(LOCK_FILE).exists());
}

#[test]
fn quit_gives_up_when_the_app_keeps_running() {
    let home = TempDir::new().unwrap();
    let instance = first(home.path());
    instance.serve(|_| {}).unwrap();

    let result = quit_running(home.path(), Duration::from_millis(300));

    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
}
