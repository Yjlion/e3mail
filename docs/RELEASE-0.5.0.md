# Draft: release notes for 0.5.0

e3mail's engine has been rewritten in Rust. The app looks and works as before.

**You have to set up your accounts again.** This version does not read the
data of 0.4 or earlier, and does not sync with devices that run it. Update all
your devices. What 0.4 stored stays where it was, untouched, and 0.4 still
opens it; mail that is only there can be saved from it as `.eml` files, and
brought in with `e3mail-cli import`. Backups made by 0.4 cannot be restored.
You get a new key, so contacts who verified you have to do so again.

**Fixed**
- Someone could make e3mail lose your secret key, by sending mail with your own
  public key in its header. Mail then became unreadable at the next start.
- Several ways to lose mail or access to it: when a first download by POP3
  broke off, when an account was pointed at another server, and when the
  keyring was locked at the start.
- One damaged file no longer makes a whole backup useless.

**New**
- Backups to SFTP on Android.
- Mail comes in even when the outgoing server cannot be reached.

Still unaudited, and a prerelease.
