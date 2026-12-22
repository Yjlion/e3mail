// SPDX-License-Identifier: MPL-2.0
//! The program itself, as scripts use it, against a mail server in memory.

use std::path::PathBuf;
use std::process::{Output, Stdio};

use e3_testsupport::FakeMailServer;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{ChildStdout, Command};

const ALICE: &str = "alice@x.test";
const BOB: &str = "bob@x.test";

struct World {
    srv: FakeMailServer,
    dir: TempDir,
}

/// A data directory.
struct Device<'a> {
    srv: &'a FakeMailServer,
    dir: PathBuf,
    env: Vec<(&'static str, &'static str)>,
}

impl World {
    async fn new() -> Self {
        let srv = FakeMailServer::start().await;
        srv.add_user(ALICE, "pw");
        srv.add_user(BOB, "pw");
        Self { srv, dir: tempfile::tempdir().unwrap() }
    }

    fn device(&self, name: &str) -> Device<'_> {
        Device { srv: &self.srv, dir: self.dir.path().join(name), env: Vec::new() }
    }

    async fn account(&self, name: &str, addr: &str) -> Device<'_> {
        let d = self.device(name);
        d.add(addr).await;
        d.json(&["sync"]).await;
        d
    }
}

impl Device<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_e3mail-cli"));
        c.arg("--data-dir").arg(&self.dir).args(args);
        c.env("E3MAIL_NO_KEYCHAIN", "1").env_remove("E3MAIL_PASSPHRASE").env_remove("RUST_LOG");
        c.envs(self.env.iter().copied()).stdin(Stdio::null()).kill_on_drop(true);
        c
    }

    async fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().await.unwrap()
    }

    /// What it prints, if all is well.
    async fn text(&self, args: &[&str]) -> String {
        let out = self.run(args).await;
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    async fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.text(args).await).unwrap()
    }

    /// Why it fails.
    async fn error(&self, args: &[&str]) -> String {
        let out = self.run(args).await;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        String::from_utf8(out.stderr).unwrap()
    }

    async fn add(&self, addr: &str) -> Value {
        let (imap, smtp) = (self.srv.imap_port.to_string(), self.srv.smtp_port.to_string());
        let servers = ["--in-host", "127.0.0.1", "--in-port", &imap, "--in-security", "plain"];
        let smtp = ["--smtp-host", "127.0.0.1", "--smtp-port", &smtp, "--smtp-security", "plain"];
        let who = ["add", "--addr", addr, "--password", "pw", "--name", addr.split('@').next().unwrap()];
        self.json(&[&who[..], &servers, &smtp].concat()).await
    }

    /// The first message with this subject under a tag.
    async fn find(&self, tag: &str, subject: &str) -> Value {
        let list = self.json(&["list", "--tag", tag]).await;
        let found = list.as_array().unwrap().iter().find(|m| m["subject"] == subject);
        found.unwrap_or_else(|| panic!("no {subject} in {tag}: {list}")).clone()
    }
}

#[tokio::test]
async fn a_conversation() {
    let w = World::new().await;
    let (a, b) = (w.account("a", ALICE).await, w.account("b", BOB).await);
    let note = w.dir.path().join("q3.csv");
    std::fs::write(&note, "account,q3\n").unwrap();
    let args = ["send", "--to", BOB, "--subject", "Numbers", "--body", "Attached.", "--important", "--attach"];
    let sent = a.json(&[&args[..], &[note.to_str().unwrap()]].concat()).await;
    assert_eq!(sent["encrypted"], false);
    a.json(&["sync"]).await;
    assert_eq!(b.json(&["sync"]).await["unverified"], 1);
    let m = b.find("unverified", "Numbers").await;
    assert_eq!((&m["from"], &m["importance"], &m["unread"]), (&json!("alice <alice@x.test>"), &json!(1), &json!(true)));
    let id = m["id"].to_string();
    let shown = b.json(&["show", &id]).await;
    assert_eq!(shown["attachments"], json!([{"name": "q3.csv", "size": 11, "type": "text/csv"}]));
    assert_eq!((&shown["held"], &shown["to"][0]["addr"]), (&json!(true), &json!(BOB)));

    assert_eq!(b.json(&["accept", ALICE]).await["released"], 1);
    let reply = b.json(&["send", "--reply-to", &id, "--body", "Off by one."]).await;
    assert_eq!(reply["encrypted"], true);
    b.json(&["sync"]).await;
    a.json(&["sync"]).await;
    let r = a.find("inbox", "Re: Numbers").await;
    assert_eq!((&r["encrypted"], &r["signed"], &r["verified"]), (&json!(true), &json!(true), &json!(false)));
    assert_eq!(r["thread"], a.find("sent", "Numbers").await["thread"]);
    let r = r["id"].to_string();
    let body = a.json(&["show", &r]).await["body"].as_str().unwrap().to_owned();
    assert!(body.starts_with("Off by one.") && body.contains("alice wrote:\n> Attached."), "{body}");
    assert!(!a.text(&["show", &r, "--raw"]).await.contains("Off by one"));
    assert!(a.text(&["show", &r, "--raw", "--decrypted"]).await.contains("Off by one"));

    // A reply to encrypted mail is encrypted, or does not go.
    let again = a.json(&["send", "--reply-to", &r, "--body", "x"]).await;
    assert_eq!(again["encrypted"], true);
    let refused = a.error(&["send", "--reply-to", &r, "--to", "carol@x.test", "--body", "x"]).await;
    assert!(refused.contains("no key for carol@x.test"), "{refused}");

    a.json(&["trash", &r]).await;
    a.find("trash", "Re: Numbers").await;
    a.json(&["restore", &r]).await;
    a.json(&["archive", &r]).await;
    a.find("archive", "Re: Numbers").await;
    assert!(a.error(&["archive", "999"]).await.contains("no message 999"));
}

#[tokio::test]
async fn contacts_and_settings() {
    let w = World::new().await;
    let a = w.device("a");
    assert!(a.error(&["list"]).await.contains("no such account"));
    a.add(ALICE).await;
    a.json(&["contact-add", "--addr", BOB, "--name", "Bob"]).await;
    assert!(a.error(&["contact-add", "--addr", BOB]).await.contains("already"));
    assert_eq!(a.json(&["contact-trust", BOB, "on"]).await["trusted"], true);
    let file = w.dir.path().join("book.vcf");
    a.text(&["contacts-export", file.to_str().unwrap()]).await;
    assert!(a.text(&["contacts-export", "--csv"]).await.contains(BOB));
    a.json(&["contact-remove", BOB]).await;
    assert_eq!(a.json(&["vcard-import", file.to_str().unwrap()]).await["added"], 1);
    assert_eq!(a.json(&["contacts"]).await[0]["name"], "Bob");
    assert_eq!(a.json(&["block", "*@spam.test"]).await, json!(["*@spam.test"]));

    assert_eq!(a.json(&["config", "trash_purge_days", "3"]).await, json!({"trash_purge_days": "3"}));
    assert_eq!(a.json(&["config", "trash_purge_days"]).await["trash_purge_days"], "3");
    for secret in ["in_password", "p2p_secret", "backup_key", "oauth_refresh"] {
        assert!(a.error(&["config", secret]).await.contains("not shown"));
    }
    let mbox = w.dir.path().join("old.mbox");
    let old = "From x Thu Jan  1 00:00:00 2026\nFrom: carol@x.test\nTo: alice@x.test\nSubject: old\n\nhi\n";
    std::fs::write(&mbox, old).unwrap();
    let imported = a.json(&["import", mbox.to_str().unwrap()]).await;
    assert_eq!(imported, json!({"added": 1, "duplicates": 0, "skipped": 0}));
    a.find("archive", "old").await;
    assert!(a.text(&["key"]).await.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
}

#[tokio::test]
async fn the_calendar() {
    let w = World::new().await;
    let (a, b) = (w.account("a", ALICE).await, w.account("b", BOB).await);
    b.json(&["contact-add", "--addr", ALICE]).await;
    let when = ["--start", "2027-05-03T12:00:00+02:00", "--end", "2027-05-03T13:00:00+02:00"];
    let what = ["calendar-add", "--title", "Lunch", "--location", "Café", "--attendee", BOB, "--send"];
    let added = a.json(&[&what[..], &when].concat()).await;
    assert_eq!(added["queued"], 1);
    let uid = added["uid"].as_str().unwrap();
    a.json(&["sync"]).await;
    b.json(&["sync"]).await;
    let m = b.find("inbox", "Invitation: Lunch").await["id"].to_string();
    let body = b.json(&["show", &m]).await["body"].to_string();
    assert!(body.contains("alice invites you to “Lunch”.") && body.contains("Where: Café"), "{body}");
    assert_eq!(b.json(&["invite-reply", &m, "tentative"]).await["queued"], 1);
    b.json(&["sync"]).await;
    a.json(&["sync"]).await;
    let range = ["calendar", "--from", "2027-05-01", "--until", "2027-06-01"];
    let e = &a.json(&range).await[0];
    assert_eq!((&e["uid"], &e["start"]), (&json!(uid), &json!("2027-05-03T10:00:00Z")));
    assert_eq!(e["attendees"], json!([{"addr": BOB, "status": "tentative"}]));
    assert_eq!(b.json(&range).await[0]["myStatus"], "tentative");
    assert!(a.text(&["calendar-export", uid]).await.contains("SUMMARY:Lunch"));

    a.json(&["calendar-cancel", uid, "--send"]).await;
    a.json(&["calendar-remove", uid]).await;
    let days = ["calendar-add", "--title", "Away", "--all-day", "--start", "2027-05-10", "--end", "2027-05-12"];
    a.json(&days).await;
    let e = &a.json(&range).await[0];
    assert_eq!((&e["allDay"], &e["end"]), (&json!(true), &json!("2027-05-13T00:00:00Z")));
    assert!(a.error(&["calendar-add", "--title", "x", "--start", "soon"]).await.contains("ISO 8601"));
    assert!(a.error(&["calendar-remove", uid]).await.contains("no such event"));
    let nothing = a.error(&["invite-reply", "1", "accept"]).await;
    assert!(nothing.contains("cannot be answered"), "{nothing}");
}

#[tokio::test]
async fn a_passphrase() {
    let w = World::new().await;
    let mut a = w.device("a");
    a.add(ALICE).await;
    assert_eq!(a.json(&["at-rest"]).await[0]["key"], "beside the mail");
    assert!(a.error(&["set-passphrase"]).await.contains("E3MAIL_NEW_PASSPHRASE"));
    a.env = vec![("E3MAIL_NEW_PASSPHRASE", "open sesame")];
    assert_eq!(a.json(&["set-passphrase"]).await[0]["key"], "passphrase");
    a.env.clear();
    assert!(a.error(&["list"]).await.contains("set E3MAIL_PASSPHRASE"));
    a.env = vec![("E3MAIL_PASSPHRASE", "wrong")];
    assert!(a.error(&["list"]).await.contains("set E3MAIL_PASSPHRASE"));
    a.env = vec![("E3MAIL_PASSPHRASE", "open sesame")];
    assert_eq!(a.json(&["list"]).await, json!([]));
    a.env.push(("E3MAIL_NEW_PASSPHRASE", ""));
    assert_eq!(a.json(&["set-passphrase"]).await[0]["key"], "beside the mail");
    a.env.clear();
    a.json(&["list"]).await;
}

/// One JSON object, from a program that is still running.
async fn next_json(out: &mut BufReader<ChildStdout>) -> Value {
    let mut text = String::new();
    while !text.ends_with("\n}\n") {
        assert!(out.read_line(&mut text).await.unwrap() > 0, "it ended after: {text}");
    }
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn two_devices() {
    let w = World::new().await;
    let a = w.account("a", ALICE).await;
    let bob = w.account("bob", BOB).await;
    // Without a relay, one of them has to stay where it was when they paired.
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port().to_string();
    let settings = [("p2p_relay", "off"), ("p2p_loopback", "1"), ("p2p_port", &port), ("device_name", "Desktop")];
    for (key, value) in settings {
        a.json(&["config", key, value]).await;
    }
    let mut offer = a.command(&["pair-offer", "--yes"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut said = BufReader::new(offer.stdout.take().unwrap());
    let code = next_json(&mut said).await["code"].as_str().unwrap().to_owned();
    let b = w.device("b");
    let joined = b.json(&["pair-join", &code, "--device-name", "Laptop"]).await;
    assert_eq!((&joined["paired"], &next_json(&mut said).await["paired"]), (&json!(true), &json!(true)));
    assert!(offer.wait().await.unwrap().success());
    assert!(b.error(&["pair-join", &code]).await.contains("already"));
    b.json(&["config", "p2p_loopback", "1"]).await;
    let (on_a, on_b) = (a.json(&["devices"]).await, b.json(&["devices"]).await);
    assert_eq!((&on_a["devices"][0]["name"], &on_b["devices"][0]["name"]), (&json!("Laptop"), &json!("Desktop")));
    assert_eq!(on_a["device"], on_b["devices"][0]["device"]);

    // What A has reaches B by mail, B answers, and neither says it twice.
    bob.json(&["send", "--to", ALICE, "--subject", "both", "--body", "hello"]).await;
    bob.json(&["sync"]).await;
    a.json(&["sync"]).await;
    let id = a.find("unverified", "both").await["id"].to_string();
    a.json(&["accept", BOB]).await;
    a.json(&["archive", &id]).await;
    assert_eq!(a.json(&["fallback-now"]).await["queued"], true);
    assert_eq!(a.json(&["fallback-now"]).await["queued"], false);
    b.json(&["sync"]).await;
    b.find("archive", "both").await;

    // And directly, while both run.
    a.json(&["trash", &id]).await;
    let (ran, _) = tokio::join!(a.json(&["run", "6"]), b.json(&["run", "9"]));
    assert_eq!(ran["status"], "online");
    assert_eq!(ran["paths"][on_b["device"].as_str().unwrap()], "direct");
    b.find("trash", "both").await;
}

#[tokio::test]
async fn backing_up_and_restoring() {
    let w = World::new().await;
    let a = w.account("a", ALICE).await;
    a.json(&["send", "--to", ALICE, "--subject", "note", "--body", "the plan"]).await;
    a.json(&["sync"]).await;
    let place = json!({"type": "folder", "path": w.dir.path().join("backups")}).to_string();
    let with = |command: &'static str, pass: &'static str| [command, "--dest", &place, "--passphrase", pass];
    assert!(a.error(&["backup-now"]).await.is_empty());
    a.json(&with("backup-setup", "long enough")).await;
    assert!(a.error(&with("backup-setup", "another")).await.contains("does not open them"));
    let first = a.json(&["backup-now"]).await;
    assert_eq!((&first["ok"], &first["error"], &first["damaged"]), (&json!(true), &json!(""), &json!(0)));
    let list = a.json(&["backup-list"]).await;
    assert_eq!((&list["snapshots"][0]["this_device"], &list["last_error"]), (&json!(true), &Value::Null));
    assert_eq!(list["snapshots"][0]["snapshot"], first["snapshot"]);

    assert!(a.error(&with("restore", "long enough")).await.contains("on this device already"));
    let b = w.device("b");
    assert!(b.error(&with("restore", "wrong")).await.contains("passphrase"));
    let restored = b.json(&with("restore", "long enough")).await;
    assert_eq!((&restored["addr"], &restored["lost"]), (&json!(ALICE), &json!(0)));
    let note = b.find("all", "note").await["id"].to_string();
    assert_eq!(b.json(&["show", &note]).await["body"], "the plan");
    a.json(&["backup-forget"]).await;
    assert!(a.error(&["backup-list"]).await.contains("not set up"));
}

#[tokio::test]
async fn what_goes_wrong_is_said() {
    let w = World::new().await;
    let a = w.device("a");
    let out = a.run(&["add", "--addr", ALICE]).await;
    assert_eq!(out.status.code(), Some(2));
    assert!(
        a.error(&["cert", "--in-host", "127.0.0.1", "--in-port", "1", "--in-security", "plain"]).await.contains("TLS")
    );
    a.add(ALICE).await;
    w.srv.add_user(ALICE, "changed");
    assert!(a.error(&["sync"]).await.contains("sign-in refused"));
}
