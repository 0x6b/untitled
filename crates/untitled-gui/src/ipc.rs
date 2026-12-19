#[cfg(unix)]
use std::env::join_paths;
#[cfg(unix)]
use std::env::split_paths;
#[cfg(unix)]
use std::env::temp_dir;
#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::fs::Permissions;
#[cfg(unix)]
use std::fs::set_permissions;
#[cfg(unix)]
use std::iter::once;
use std::{
    env::{current_exe, var_os},
    ffi::OsStr,
    fs::{read_to_string, write},
    io::{Error, Read, Result, Write},
    path::{Path, PathBuf, absolute},
    sync::mpsc::{Sender, channel},
    thread::{sleep, spawn},
    time::Duration,
};

use async_channel::{Receiver, bounded};
use interprocess::local_socket::{GenericFilePath, ListenerOptions, Stream, prelude::*};
#[cfg(windows)]
use interprocess::os::windows::security_descriptor;
use portable_pty::CommandBuilder;
use tempfile::{Builder, NamedTempFile, TempDir, TempPath};
use untitled_host::runtime_log::{event, failure};
#[cfg(windows)]
use widestring::u16cstr;

pub struct Request {
    pub path: PathBuf,
    pub reply: Sender<Result<()>>,
}
pub struct Endpoint {
    dir: TempDir,
    address: PathBuf,
}

impl Endpoint {
    pub fn publish(&self, file: &Path) -> Result<TempPath> {
        let mut tmp = NamedTempFile::new_in(file.parent().unwrap())?;
        tmp.write_all(self.dir.path().file_name().unwrap().as_encoded_bytes())?;
        tmp.persist(file)?;
        TempPath::try_from_path(file)
    }
    pub fn create() -> Result<(Self, Receiver<Request>)> {
        let mut builder = Builder::new();
        builder.prefix("untitled-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir()?;
        let helper = dir.path().join("uopen");
        write(&helper, include_bytes!("uopen.fish"))?;
        #[cfg(unix)]
        let address = {
            use std::os::unix::fs::PermissionsExt;
            set_permissions(helper, Permissions::from_mode(0o700))?;
            dir.path().join("socket")
        };
        #[cfg(windows)]
        let address = Path::new(r"\\.\pipe").join(dir.path().file_name().unwrap());
        let opts = ListenerOptions::new().name(address.as_path().to_fs_name::<GenericFilePath>()?);
        #[cfg(windows)]
        let opts = {
            use interprocess::os::windows::{
                local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
            };
            opts.security_descriptor(security_descriptor::SecurityDescriptor::deserialize(
                u16cstr!("D:P(A;;GA;;;OW)"),
            )?)
        };
        let listener = opts.create_sync()?;
        let (tx, rx) = bounded(1);
        spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let result = (|| -> Result<()> {
                    let mut len = [0; 4];
                    stream.read_exact(&mut len)?;
                    let len = u32::from_le_bytes(len) as usize;
                    if len > 131072 {
                        return Err(Error::other("Path too long"));
                    }
                    let mut buf = vec![0; len];
                    stream.read_exact(&mut buf)?;
                    #[cfg(unix)]
                    let path = {
                        use std::os::unix::ffi::OsStringExt;
                        PathBuf::from(OsString::from_vec(buf))
                    };
                    #[cfg(windows)]
                    let path = PathBuf::from(String::from_utf8(buf).map_err(Error::other)?);
                    if !path.is_absolute() {
                        return Err(Error::other("Expected absolute path"));
                    }
                    let (reply, result) = channel();
                    tx.send_blocking(Request { path, reply })
                        .map_err(|_| Error::other("Editor closed"))?;
                    result.recv().map_err(Error::other)?
                })();
                // An explicit success byte distinguishes completion from a lost GUI.
                match result {
                    Ok(()) => {
                        event("ipc.opened_tab");
                        let _ = stream.write_all(&[0]);
                    }
                    Err(e) => {
                        failure("ipc.open_tab_failed", &e);
                        let _ = write!(stream, "!{e}");
                    }
                }
            }
        });
        Ok((Self { dir, address }, rx))
    }
    pub fn configure(&self, cmd: &mut CommandBuilder) -> Result<()> {
        cmd.env("UNTITLED_IPC", &self.address);
        cmd.env("UNTITLED_GUI", current_exe()?);
        #[cfg(unix)]
        {
            let path = cmd.get_env("PATH").unwrap_or(OsStr::new(""));
            let path = join_paths(once(self.dir.path().to_owned()).chain(split_paths(path)))
                .map_err(Error::other)?;
            cmd.env("PATH", path);
        }
        #[cfg(windows)]
        {
            cmd.env("UNTITLED_BIN", self.dir.path());
            cmd.env("UNTITLED_WSL", "1");
            let existing = cmd.get_env("WSLENV").unwrap_or(OsStr::new("")).to_string_lossy();
            let vars =
                format!("UNTITLED_IPC:UNTITLED_GUI/pu:UNTITLED_BIN/pu:UNTITLED_WSL/u:{existing}");
            cmd.env("WSLENV", vars.trim_end_matches(':'));
            cmd.args([
                "--exec",
                "/bin/sh",
                "-c",
                r#"export PATH="$UNTITLED_BIN:$PATH"; exec "${SHELL:-/bin/sh}""#,
            ]);
        }
        Ok(())
    }
}

pub fn open(path: &Path) -> Result<()> {
    let address = var_os("UNTITLED_IPC")
        .ok_or_else(|| Error::other("Run uopen in the integrated terminal"))?;
    send(path, Stream::connect(Path::new(&address).to_fs_name::<GenericFilePath>()?)?)
}

pub fn forward(file: &Path, paths: &[PathBuf]) -> Result<()> {
    let connect = || -> Result<Stream> {
        let token = read_to_string(file)?;
        if !token
            .strip_prefix("untitled-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(Error::other("Invalid GUI endpoint"));
        }
        #[cfg(windows)]
        let address = Path::new(r"\\.\pipe").join(token);
        #[cfg(unix)]
        let address = temp_dir().join(token).join("socket");
        Stream::connect(address.as_path().to_fs_name::<GenericFilePath>()?)
    };
    // The first GUI may still be publishing its endpoint. Retry discovery only,
    // never an open request that could already have reached the editor.
    for path in paths {
        let mut stream = connect();
        for _ in 0..20 {
            if stream.is_ok() {
                break;
            }
            sleep(Duration::from_millis(25));
            stream = connect();
        }
        send(
            path,
            stream.map_err(|e| Error::other(format!("Cannot reach the running GUI: {e}")))?,
        )?;
    }
    Ok(())
}

fn send(path: &Path, mut stream: Stream) -> Result<()> {
    let path = absolute(path)?;
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes()
    };
    #[cfg(windows)]
    let bytes = path
        .to_str()
        .ok_or_else(|| Error::other("Invalid Unicode path"))?
        .as_bytes();
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(bytes)?;
    let mut status = [0];
    stream.read_exact(&mut status)?;
    if status == [0] {
        return Ok(());
    }
    let mut msg = String::new();
    stream.take(8192).read_to_string(&mut msg)?;
    Err(Error::other(msg))
}

#[test]
fn another_launch_can_forward_files_without_a_terminal() -> Result<()> {
    let state = TempDir::new()?;
    let file = state.path().join("gui.endpoint");
    let (endpoint, requests) = Endpoint::create()?;
    let _registration = endpoint.publish(&file)?;
    let paths = [PathBuf::from("notes.md"), PathBuf::from("次の メモ.md")];
    let server = spawn(move || {
        let mut received = Vec::new();
        for _ in 0..2 {
            let req = requests.recv_blocking().unwrap();
            received.push(req.path);
            req.reply.send(Ok(())).unwrap();
        }
        received
    });
    forward(&file, &paths)?;
    assert_eq!(server.join().unwrap(), [absolute(&paths[0])?, absolute(&paths[1])?]);
    Ok(())
}
