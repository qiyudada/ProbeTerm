//! Network protocols and external tools (owned by the protocols port).
//!
//! SSH/SFTP/FTP/Telnet are implemented in-process (russh, russh-sftp,
//! suppaftp, tokio) so a release needs no external `ssh`/`sftp`/python; only
//! RDP still launches the OS client.
//!
//! | Module      | Serves                                                        |
//! |-------------|---------------------------------------------------------------|
//! | [`adb`]     | `/api/adb/connect`, device list, interactive shell            |
//! | [`ssh`]     | `/api/ssh/connect`, `send-text`, `disconnect`, `ssh.ready`     |
//! | [`sftp`]    | `/api/sftp/*`, `/api/ssh/cwd`                                  |
//! | [`ftp`]     | `/api/ftp/{list,upload,download,delete}`                       |
//! | [`telnet`]  | `/api/telnet/connect`, `send-text`, `disconnect`               |
//! | [`rdp`]     | `/api/rdp/preview`, `tool rdp`                                 |
//! | [`editor`]  | `/api/editor/{detect,test,open}`, `/api/system/open-path`      |
//! | [`tools`]   | `probex tools` manifests and executable discovery              |
//! | [`transfer`]| raw / XMODEM / YMODEM / ZMODEM serial file transfer framing    |

// `ProbeXError` is the workspace-wide error type; boxing it is not ours to decide.
#![allow(clippy::result_large_err)]

pub mod adb;
pub mod common;
pub mod editor;
pub mod ftp;
pub mod rdp;
pub mod sftp;
pub mod ssh;
pub mod telnet;
pub mod tools;
pub mod transfer;

pub use adb::{AdbConnectOptions, AdbSession};
pub use common::{CancelFlag, RemoteEntry, SessionEvent, TransferControl, TransferProgress};
pub use sftp::{SftpContext, SshSessionProvider};
pub use ssh::{SshConnectOptions, SshEvent, SshSession};
pub use telnet::{TelnetConnectOptions, TelnetEvent, TelnetSession};
