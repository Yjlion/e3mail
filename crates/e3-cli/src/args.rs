// SPDX-License-Identifier: MPL-2.0
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use e3core::engine::Incoming;
use e3core::mail::ical::PartStat;
use e3core::mail::{SendEncryption, Tag};
use e3core::net::Security;

/// The release's, which the build says; the crate's own does not follow it.
const VERSION: &str = match option_env!("E3MAIL_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// e3mail without a screen. One command at a time, JSON on stdout, and an
/// exit code other than 0 if something went wrong. Accounts guarded by a
/// passphrase are opened with the one in E3MAIL_PASSPHRASE.
#[derive(Parser)]
#[command(name = "e3mail-cli", version = VERSION)]
pub struct Cli {
    /// Where the accounts are kept
    #[arg(long, global = true, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
    /// Which account, by its id (the selected one if not given)
    #[arg(long, global = true, value_name = "ID")]
    pub account: Option<i32>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// List the accounts
    Accounts,
    /// Find the server settings for an address
    Discover {
        #[arg(long)]
        addr: String,
    },
    /// Show a server's certificate, to check before trusting it with
    /// `add --in-cert` or `--smtp-cert`
    Cert {
        #[arg(long, default_value = "imap")]
        protocol: Speaks,
        #[arg(long, value_name = "HOST")]
        in_host: String,
        #[arg(long, value_name = "PORT")]
        in_port: u16,
        #[arg(long, default_value = "ssl")]
        in_security: Secure,
    },
    /// Add an account
    Add(Box<Add>),
    /// Send what is waiting and fetch once: what is new, and a page of older mail
    Sync,
    /// Run the account as the app does, with its other devices, for a while
    Run {
        #[arg(default_value_t = 30)]
        seconds: u64,
    },
    /// List messages
    List {
        /// inbox, unverified, sent, drafts, archive, trash or all
        #[arg(long, default_value = "inbox")]
        tag: Tag,
        /// Only those with all of these words
        #[arg(long, value_name = "TEXT", default_value = "")]
        search: String,
    },
    /// Show a message
    Show {
        id: i64,
        /// The original instead, as it was received or sent
        #[arg(long)]
        raw: bool,
        /// With --raw: decrypted, as an .eml anyone can read
        #[arg(long, requires = "raw")]
        decrypted: bool,
    },
    /// Mark a message read, as opening it in the app does (that may send a
    /// receipt or start its timer)
    Read {
        id: i64,
    },
    /// Queue a message; `sync` sends it
    Send(Box<Send>),
    /// Take in the messages of an .eml or mbox file
    Import {
        file: PathBuf,
    },
    /// Accept a sender whose mail waits in Unverified
    Accept {
        addr: String,
    },
    /// Block an address or a pattern such as *@example.org
    Block {
        pattern: String,
    },
    Unblock {
        pattern: String,
    },
    /// Move a message to Trash
    Trash {
        id: i64,
    },
    Archive {
        id: i64,
    },
    /// Take a message out of Trash; or, with --dest, make an account from a backup
    Restore {
        #[arg(required_unless_present = "dest", conflicts_with = "dest")]
        id: Option<i64>,
        /// Where the backups are, as for backup-setup
        #[arg(long, value_name = "JSON", requires = "passphrase")]
        dest: Option<String>,
        #[arg(long, value_name = "SECRET", default_value = "")]
        dest_secret: String,
        #[arg(long, value_name = "TEXT", requires = "dest")]
        passphrase: Option<String>,
        /// Which backup (the newest if not given)
        #[arg(long, value_name = "NAME", requires = "dest")]
        snapshot: Option<String>,
        /// What this device is called there
        #[arg(long, value_name = "NAME", requires = "dest")]
        device_name: Option<String>,
    },
    /// List the contacts
    Contacts,
    ContactAdd {
        #[arg(long)]
        addr: String,
        #[arg(long, default_value = "")]
        name: String,
    },
    ContactRemove {
        addr: String,
    },
    /// Trust someone's mail or not, or leave it to the address book
    ContactTrust {
        addr: String,
        trust: TrustChoice,
    },
    /// Import contacts from a vCard file
    VcardImport {
        file: PathBuf,
    },
    /// Export the address book as vCard 4.0
    #[command(alias = "vcard-export")]
    ContactsExport {
        /// To standard output if not given
        file: Option<PathBuf>,
        #[arg(long)]
        csv: bool,
    },
    /// List the events in a range: the next 30 days if not given
    Calendar {
        /// ISO 8601
        #[arg(long, value_name = "TIME")]
        from: Option<String>,
        #[arg(long, value_name = "TIME")]
        until: Option<String>,
    },
    CalendarAdd(Box<CalendarAdd>),
    CalendarCancel {
        uid: String,
        /// Tell the attendees by mail
        #[arg(long)]
        send: bool,
    },
    /// Take an event out of this calendar and tell no one
    CalendarRemove {
        uid: String,
    },
    /// Print an event as iCalendar
    CalendarExport {
        uid: String,
    },
    /// Answer the invitation in a message
    InviteReply {
        id: i64,
        answer: Answer,
    },
    /// Put an invitation's event in the calendar without answering
    InviteAdd {
        id: i64,
    },
    /// Read or change a setting of the account
    Config {
        key: String,
        value: Option<String>,
    },
    /// Do now what is due: empty Trash, let go of old originals
    Housekeeping,
    /// Print this account's public key
    Key,
    /// Show what guards each account's encryption key on this device
    AtRest,
    /// Guard every account with the passphrase in E3MAIL_NEW_PASSPHRASE;
    /// an empty one removes it
    SetPassphrase,
    /// Print this account's SecureJoin code, for others to verify you with
    VerifyInvite {
        /// A new one: earlier ones stop working
        #[arg(long)]
        renew: bool,
    },
    /// Verify the person whose code this is; both sides then need to `sync`
    VerifyJoin {
        code: String,
    },
    /// Show how the verifications started here are going
    VerifyStatus,
    /// List this account's devices
    Devices,
    /// Mail the other devices what changed here, if one lacks it
    FallbackNow,
    /// Print a code for a new device, wait for it, and send it a copy
    PairOffer {
        /// Let in the device that asks, without asking
        #[arg(long)]
        yes: bool,
    },
    /// Become a device of the account a code is for
    PairJoin {
        code: String,
        /// What the other devices call this one
        #[arg(long, value_name = "NAME")]
        device_name: Option<String>,
    },
    /// Back this account up from now on, encrypted. Exits with 3 and shows
    /// the server's key or certificate if that has to be trusted first
    BackupSetup {
        #[command(flatten)]
        to: Repository,
    },
    /// Back up now
    BackupNow,
    /// List the backups
    BackupList,
    /// Stop backing up from this device; what is there stays
    BackupForget,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Speaks {
    Imap,
    Pop3,
    Smtp,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Fetches {
    Imap,
    Pop3,
}

impl From<Fetches> for Incoming {
    fn from(f: Fetches) -> Self {
        match f {
            Fetches::Imap => Self::Imap,
            Fetches::Pop3 => Self::Pop3,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Secure {
    Ssl,
    Starttls,
    Plain,
}

impl From<Secure> for Security {
    fn from(s: Secure) -> Self {
        match s {
            Secure::Ssl => Self::Tls,
            Secure::Starttls => Self::StartTls,
            Secure::Plain => Self::Plain,
        }
    }
}

#[derive(Args)]
pub struct Add {
    #[arg(long)]
    pub addr: String,
    #[arg(long, default_value = "")]
    pub name: String,
    #[arg(long, required_unless_present = "oauth", conflicts_with = "oauth")]
    pub password: Option<String>,
    /// Sign in with google or microsoft in a browser instead of a password
    #[arg(long, value_name = "PROVIDER")]
    pub oauth: Option<String>,
    #[arg(long, default_value = "imap")]
    pub protocol: Fetches,
    /// Servers that are not given are looked up
    #[arg(long, value_name = "HOST")]
    pub in_host: Option<String>,
    #[arg(long, value_name = "PORT")]
    pub in_port: Option<u16>,
    #[arg(long)]
    pub in_security: Option<Secure>,
    #[arg(long, value_name = "HOST")]
    pub smtp_host: Option<String>,
    #[arg(long, value_name = "PORT")]
    pub smtp_port: Option<u16>,
    #[arg(long)]
    pub smtp_security: Option<Secure>,
    /// Trust this certificate for the incoming server
    #[arg(long, value_name = "SHA256")]
    pub in_cert: Option<String>,
    /// Trust this certificate for the SMTP server
    #[arg(long, value_name = "SHA256")]
    pub smtp_cert: Option<String>,
    /// Accept any certificate (for test servers only)
    #[arg(long, conflicts_with_all = ["in_cert", "smtp_cert"])]
    pub insecure: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Encrypt {
    Auto,
    Required,
    Plaintext,
}

impl From<Encrypt> for SendEncryption {
    fn from(e: Encrypt) -> Self {
        match e {
            Encrypt::Auto => Self::Auto,
            Encrypt::Required => Self::Required,
            Encrypt::Plaintext => Self::Plaintext,
        }
    }
}

#[derive(Args)]
pub struct Send {
    /// Addresses, separated by commas
    #[arg(long, value_name = "LIST", required_unless_present = "reply_to")]
    pub to: Option<String>,
    #[arg(long, value_name = "LIST", default_value = "")]
    pub cc: String,
    #[arg(long, value_name = "LIST", default_value = "")]
    pub bcc: String,
    #[arg(long, value_name = "TEXT")]
    pub subject: Option<String>,
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub body: String,
    /// Can be given more than once
    #[arg(long, value_name = "FILE")]
    pub attach: Vec<PathBuf>,
    /// The message this replies to
    #[arg(long, value_name = "ID")]
    pub reply_to: Option<i64>,
    /// When not given: auto, or as the message replied to was
    #[arg(long)]
    pub encrypt: Option<Encrypt>,
    #[arg(long)]
    pub important: bool,
    /// Ask for a read receipt
    #[arg(long)]
    pub receipt: bool,
    /// It goes to Trash this long after it is read
    #[arg(long, value_name = "SECONDS", default_value_t = 0, value_parser = clap::value_parser!(i64).range(0..))]
    pub disappear: i64,
}

/// Put an event in the calendar
#[derive(Args)]
pub struct CalendarAdd {
    #[arg(long)]
    pub title: String,
    /// ISO 8601; a date with --all-day
    #[arg(long, value_name = "TIME")]
    pub start: String,
    /// An hour later if not given; with --all-day the last day
    #[arg(long, value_name = "TIME")]
    pub end: Option<String>,
    #[arg(long)]
    pub all_day: bool,
    #[arg(long, default_value = "")]
    pub location: String,
    /// Someone to invite; can be given more than once
    #[arg(long, value_name = "ADDR")]
    pub attendee: Vec<String>,
    /// Such as FREQ=WEEKLY;BYDAY=MO
    #[arg(long, default_value = "")]
    pub rrule: String,
    /// Minutes before the start
    #[arg(long, value_name = "MINUTES")]
    pub reminder: Option<i64>,
    /// Invite the attendees by mail
    #[arg(long)]
    pub send: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Answer {
    Accept,
    Tentative,
    Decline,
}

impl From<Answer> for PartStat {
    fn from(a: Answer) -> Self {
        match a {
            Answer::Accept => Self::Accepted,
            Answer::Tentative => Self::Tentative,
            Answer::Decline => Self::Declined,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum TrustChoice {
    On,
    Off,
    Auto,
}

impl From<TrustChoice> for Option<bool> {
    fn from(t: TrustChoice) -> Self {
        match t {
            TrustChoice::On => Some(true),
            TrustChoice::Off => Some(false),
            TrustChoice::Auto => None,
        }
    }
}

#[derive(Args)]
pub struct Repository {
    /// Where, as JSON: {"type":"folder","path":…}, or webdav, s3, sftp, gdrive, onedrive
    #[arg(long, value_name = "JSON")]
    pub dest: String,
    /// The password or secret key for it
    #[arg(long, value_name = "SECRET", default_value = "")]
    pub dest_secret: String,
    /// What opens the backups
    #[arg(long, value_name = "TEXT")]
    pub passphrase: String,
}
