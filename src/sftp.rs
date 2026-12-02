//! A small SFTP version 3 client (draft-ietf-secsh-filexfer-02) for browsing SSH hosts.
//!
//! It runs the system `ssh` as `ssh -s host sftp` and speaks SFTP over its stdin and stdout,
//! the way sshfs does, so the user's ~/.ssh/config (keys, agent, ProxyJump, ControlMaster,
//! known_hosts) works just as it does on the command line.
//!
//! One writer under a lock sends requests, and one reader thread hands each reply to whoever
//! waits for its request id. Any number of threads can share a `Session`, and a long transfer
//! never holds up a folder listing.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Packet types.
const FXP_INIT: u8 = 1;
const FXP_VERSION: u8 = 2;
const FXP_OPEN: u8 = 3;
const FXP_CLOSE: u8 = 4;
const FXP_READ: u8 = 5;
const FXP_WRITE: u8 = 6;
const FXP_LSTAT: u8 = 7;
const FXP_SETSTAT: u8 = 9;
const FXP_OPENDIR: u8 = 11;
const FXP_READDIR: u8 = 12;
const FXP_REMOVE: u8 = 13;
const FXP_MKDIR: u8 = 14;
const FXP_RMDIR: u8 = 15;
const FXP_REALPATH: u8 = 16;
const FXP_STAT: u8 = 17;
const FXP_RENAME: u8 = 18;
const FXP_READLINK: u8 = 19;
const FXP_SYMLINK: u8 = 20;
const FXP_STATUS: u8 = 101;
const FXP_HANDLE: u8 = 102;
const FXP_DATA: u8 = 103;
const FXP_NAME: u8 = 104;
const FXP_ATTRS: u8 = 105;
const FXP_EXTENDED: u8 = 200;
const FXP_EXTENDED_REPLY: u8 = 201;

// Status codes.
const FX_OK: u32 = 0;
const FX_EOF: u32 = 1;
const FX_NO_SUCH_FILE: u32 = 2;
const FX_PERMISSION_DENIED: u32 = 3;
const FX_BAD_MESSAGE: u32 = 5;
const FX_NO_CONNECTION: u32 = 6;
const FX_CONNECTION_LOST: u32 = 7;
const FX_OP_UNSUPPORTED: u32 = 8;

// Which attributes are present.
const ATTR_SIZE: u32 = 0x1;
const ATTR_UIDGID: u32 = 0x2;
const ATTR_PERMISSIONS: u32 = 0x4;
const ATTR_ACMODTIME: u32 = 0x8;
const ATTR_EXTENDED: u32 = 0x8000_0000;

// Open flags.
const FXF_READ: u32 = 0x1;
const FXF_WRITE: u32 = 0x2;
const FXF_CREAT: u32 = 0x8;
const FXF_EXCL: u32 = 0x20;

// File type bits in `perm`, the same on every Unix.
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

/// Bytes per READ or WRITE when the server doesn't send limits@openssh.com.
const CHUNK: u32 = 32 * 1024;
/// The most per READ or WRITE, whatever the server allows. It's OpenSSH's own limit.
const MAX_CHUNK: u32 = 255 * 1024;
/// How many bytes a transfer keeps in flight, to keep a fast or distant link busy.
const IN_FLIGHT: usize = 16 << 20;
/// The largest reply accepted. OpenSSH sends at most 256 KiB, so far bigger means garbage.
const MAX_PACKET: usize = 4 << 20;
/// Lines of ssh's stderr kept to explain a failure.
const TAIL: usize = 8;

const CLOSED: &str = "Connection closed";
const NOT_SFTP: &str = "The server's reply isn't SFTP (does the remote login print text?)";

pub struct Session {
    state: Arc<Mutex<State>>,
    stdin: Mutex<ChildStdin>,
    /// Optional only so that drop can hand it to a thread that reaps it.
    child: Option<Child>,
    next_id: AtomicU32,
    read_chunk: u32,
    write_chunk: u32,
    /// Names of the extensions the server offered in VERSION.
    extensions: Vec<Vec<u8>>,
}

// Callers share one session across threads.
const _: () = {
    const fn shareable<T: Send + Sync>() {}
    shareable::<Session>();
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attrs {
    pub size: Option<u64>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    /// Permission bits including the file type bits (S_IFMT), as sftp sends them.
    pub perm: Option<u32>,
    pub atime: Option<u32>,
    pub mtime: Option<u32>,
}

impl Attrs {
    pub fn is_dir(&self) -> bool {
        self.file_type() == Some(S_IFDIR)
    }

    pub fn is_symlink(&self) -> bool {
        self.file_type() == Some(S_IFLNK)
    }

    pub fn is_file(&self) -> bool {
        self.file_type() == Some(S_IFREG)
    }

    pub fn modified(&self) -> Option<SystemTime> {
        self.mtime
            .map(|secs| UNIX_EPOCH + Duration::from_secs(secs.into()))
    }

    fn file_type(&self) -> Option<u32> {
        self.perm.map(|perm| perm & S_IFMT)
    }
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: OsString,
    pub attrs: Attrs,
}

impl Session {
    /// Runs `ssh -T [-o BatchMode=yes] -o ConnectTimeout=15 -s -- <host> sftp` and does the
    /// INIT/VERSION handshake. stderr is always captured: ssh asks for passwords, passphrases
    /// and host keys on /dev/tty, so `prompt` only drops BatchMode, and the caller must have
    /// left the TUI first. If ssh gives up, the error is its last meaningful line on stderr.
    /// Rejects a host starting with '-' (InvalidInput).
    pub fn connect(host: &str, prompt: bool) -> io::Result<Session> {
        if host.starts_with('-') {
            let msg = "A host name can't start with '-'";
            return Err(io::Error::new(ErrorKind::InvalidInput, msg));
        }
        let mut ssh = Command::new("ssh");
        ssh.arg("-T");
        if !prompt {
            ssh.args(["-o", "BatchMode=yes"]);
        }
        // Keepalives notice a network that silently went away within about
        // 45 seconds, instead of leaving calls hanging until TCP gives up.
        ssh.args(["-o", "ConnectTimeout=15"])
            .args([
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
            ])
            .args(["-s", "--", host, "sftp"])
            .stderr(Stdio::piped());
        Session::start(ssh)
    }

    /// Speaks SFTP to `command`'s stdin/stdout (piped by this function), e.g. a local
    /// sftp-server in tests. If the caller piped stderr too, it explains a failure.
    pub fn start(mut command: Command) -> io::Result<Session> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
        let stderr = child.stderr.take().map(Stderr::drain).transpose()?;

        let extensions = match hello(&mut stdin, &mut stdout) {
            Ok(extensions) => extensions,
            Err(err) => {
                // ssh may still be running when what came back wasn't SFTP.
                let _ = child.kill();
                let _ = child.wait();
                return Err(ended(err, stderr.as_ref()));
            }
        };

        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        thread::Builder::new()
            .name("sftp".into())
            .spawn(move || deliver(stdout, &shared, stderr.as_ref()))?;

        let mut session = Session {
            state,
            stdin: Mutex::new(stdin),
            child: Some(child),
            next_id: AtomicU32::new(1),
            read_chunk: CHUNK,
            write_chunk: CHUNK,
            extensions,
        };
        // Every server takes 32 KiB. OpenSSH takes far more, and says so.
        if let Ok((read, write)) = session.limits() {
            session.read_chunk = read;
            session.write_chunk = write;
        }
        Ok(session)
    }

    /// Bytes per READ and per WRITE, from limits@openssh.com.
    fn limits(&self) -> io::Result<(u32, u32)> {
        let reply = self.call(self.extended("limits@openssh.com")?)?;
        let mut body = reply.expect(FXP_EXTENDED_REPLY)?;
        let _max_packet = body.u64()?;
        Ok((chunk(body.u64()?), chunk(body.u64()?)))
    }

    /// Whether the connection is still up.
    pub fn is_open(&self) -> bool {
        self.state.lock().unwrap().closed.is_none()
    }

    /// realpath(".") is the login folder.
    pub fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        self.name(Msg::new(FXP_REALPATH).path(path))
    }

    /// Everything in `path` except "." and "..". Attrs are as READDIR gives them (lstat-like).
    pub fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let handle = self.handle(Msg::new(FXP_OPENDIR).path(path))?;
        let entries = self.read_entries(&handle);
        self.release(&handle);
        entries
    }

    pub fn stat(&self, path: &Path) -> io::Result<Attrs> {
        self.call(Msg::new(FXP_STAT).path(path))?
            .expect(FXP_ATTRS)?
            .attrs()
    }

    pub fn lstat(&self, path: &Path) -> io::Result<Attrs> {
        self.call(Msg::new(FXP_LSTAT).path(path))?
            .expect(FXP_ATTRS)?
            .attrs()
    }

    pub fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.name(Msg::new(FXP_READLINK).path(path))
    }

    /// Makes symlink `link` pointing at `target`. The draft puts the link first, but OpenSSH
    /// swapped the two long ago and every client follows OpenSSH, so the target goes first.
    pub fn symlink(&self, target: &Path, link: &Path) -> io::Result<()> {
        self.ok(Msg::new(FXP_SYMLINK).path(target).path(link))
            .map_err(|err| self.clash(err, link))
    }

    pub fn mkdir(&self, path: &Path, mode: u32) -> io::Result<()> {
        let attrs = Attrs {
            perm: Some(mode),
            ..Attrs::default()
        };
        self.ok(Msg::new(FXP_MKDIR).path(path).attrs(&attrs))
            .map_err(|err| self.clash(err, path))
    }

    pub fn rmdir(&self, path: &Path) -> io::Result<()> {
        self.ok(Msg::new(FXP_RMDIR).path(path))
    }

    pub fn remove(&self, path: &Path) -> io::Result<()> {
        self.ok(Msg::new(FXP_REMOVE).path(path))
    }

    /// Plain SSH_FXP_RENAME: fails when `to` exists (never overwrites).
    pub fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.ok(Msg::new(FXP_RENAME).path(from).path(to))
            .map_err(|err| self.clash(err, to))
    }

    /// Replaces `to` with `from` in one step, via posix-rename@openssh.com. Unsupported when
    /// the server lacks it.
    pub fn posix_rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.ok(self
            .extended("posix-rename@openssh.com")?
            .path(from)
            .path(to))
    }

    /// Sets only the fields that are Some (perm, atime+mtime together, size, uid/gid).
    pub fn setstat(&self, path: &Path, attrs: &Attrs) -> io::Result<()> {
        // SFTP sets atime with mtime and uid with gid, so a missing half keeps its value.
        let mut attrs = *attrs;
        let half_times = attrs.atime.is_some() != attrs.mtime.is_some();
        let half_owner = attrs.uid.is_some() != attrs.gid.is_some();
        if half_times || half_owner {
            let now = self.stat(path)?;
            if half_times {
                attrs.atime = attrs.atime.or(now.atime);
                attrs.mtime = attrs.mtime.or(now.mtime);
            }
            if half_owner {
                attrs.uid = attrs.uid.or(now.uid);
                attrs.gid = attrs.gid.or(now.gid);
            }
        }
        self.ok(Msg::new(FXP_SETSTAT).path(path).attrs(&attrs))
    }

    /// Free bytes for the user on the disk holding `path`, via statvfs@openssh.com;
    /// Unsupported when the server lacks it.
    pub fn free_space(&self, path: &Path) -> io::Result<u64> {
        let reply = self.call(self.extended("statvfs@openssh.com")?.path(path))?;
        let mut body = reply.expect(FXP_EXTENDED_REPLY)?;
        let _bsize = body.u64()?;
        let frsize = body.u64()?;
        let _blocks = body.u64()?;
        let _bfree = body.u64()?;
        let bavail = body.u64()?;
        Ok(bavail.saturating_mul(frsize))
    }

    /// Streams the file into `out`, with many READs in flight. `progress` gets the bytes
    /// written so far after each chunk; returning false stops with ErrorKind::Interrupted.
    /// Returns the bytes written. `limit`: stop after this many bytes (for previews that need
    /// only the start of a file); None for the whole file.
    pub fn download(
        &self,
        path: &Path,
        out: &mut dyn Write,
        limit: Option<u64>,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<u64> {
        let open = Msg::new(FXP_OPEN)
            .path(path)
            .u32(FXF_READ)
            .attrs(&Attrs::default());
        let handle = self.handle(open)?;
        let result = self.read_file(&handle, out, limit.unwrap_or(u64::MAX), progress);
        self.release(&handle);
        result
    }

    /// Creates `path` with CREAT|EXCL (never overwrites, AlreadyExists if it's there) and the
    /// given mode, and streams `input` into it with many WRITEs in flight, same progress
    /// contract. On error or stop it closes and removes the partial file. Returns bytes written.
    pub fn upload(
        &self,
        input: &mut dyn Read,
        path: &Path,
        mode: u32,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<u64> {
        let attrs = Attrs {
            perm: Some(mode),
            ..Attrs::default()
        };
        let flags = FXF_WRITE | FXF_CREAT | FXF_EXCL;
        let open = Msg::new(FXP_OPEN).path(path).u32(flags).attrs(&attrs);
        let handle = self.handle(open).map_err(|err| self.clash(err, path))?;
        let written = self.write_file(&handle, input, progress);
        // Closing can report a failed write too.
        let closed = self.ok(Msg::new(FXP_CLOSE).bytes(&handle));
        match (written, closed) {
            (Ok(written), Ok(())) => Ok(written),
            (Err(err), _) | (Ok(_), Err(err)) => {
                let _ = self.remove(path);
                Err(err)
            }
        }
    }

    /// Keeps READs in flight and writes their data in order. The server may send less than
    /// asked for, and then the rest is asked for again before anything later is written.
    fn read_file(
        &self,
        handle: &[u8],
        out: &mut dyn Write,
        end: u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<u64> {
        let read = |offset: u64, len: u64| {
            let msg = Msg::new(FXP_READ).bytes(handle).u64(offset).u32(len as u32);
            Ok::<_, io::Error>((offset, len, self.send(msg)?))
        };
        let mut pending = VecDeque::new();
        let mut next = 0;
        let mut written = 0;
        loop {
            while next < end && pending.len() < in_flight(self.read_chunk) {
                let len = u64::from(self.read_chunk).min(end - next);
                pending.push_back(read(next, len)?);
                next += len;
            }
            let Some((offset, len, reply)) = pending.pop_front() else {
                return Ok(written);
            };
            let reply = self.wait(reply)?;
            let data = match reply.expect(FXP_DATA) {
                Ok(mut body) => body.bytes()?,
                // The file ends here. Anything still in flight is past the end, so it's dropped.
                Err(err) if err.kind() == ErrorKind::UnexpectedEof => return Ok(written),
                Err(err) => return Err(err),
            };
            let got = data.len() as u64;
            if got == 0 || got > len {
                return Err(malformed());
            }
            out.write_all(data)?;
            written += got;
            if got < len {
                pending.push_front(read(offset + got, len - got)?);
            }
            if !progress(written) {
                return Err(stopped());
            }
        }
    }

    /// Keeps WRITEs in flight. Progress counts what the server has confirmed.
    fn write_file(
        &self,
        handle: &[u8],
        input: &mut dyn Read,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<u64> {
        let chunk = self.write_chunk as usize;
        let mut buf = Vec::with_capacity(chunk);
        let mut pending = VecDeque::new();
        let mut offset = 0;
        let mut more = true;
        let mut written = 0;
        loop {
            let room = more && pending.len() < in_flight(self.write_chunk);
            if room {
                buf.clear();
                (&mut *input).take(chunk as u64).read_to_end(&mut buf)?;
                // A short chunk means the input has ended.
                more = buf.len() == chunk;
                if !buf.is_empty() {
                    let msg = Msg::new(FXP_WRITE).bytes(handle).u64(offset).bytes(&buf);
                    pending.push_back((buf.len() as u64, self.send(msg)?));
                    offset += buf.len() as u64;
                }
            }
            // Sending blocks while a slow link drains, so the window takes seconds to fill.
            // Until it's full, only replies already in are taken: progress and a stop
            // shouldn't wait for all of it to go out.
            let (len, reply) = match pending.pop_front() {
                None => return Ok(written),
                Some((len, reply)) if room => match reply.try_recv() {
                    Ok(reply) => (len, reply),
                    Err(mpsc::TryRecvError::Empty) => {
                        pending.push_front((len, reply));
                        continue;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => (len, self.wait(reply)?),
                },
                Some((len, reply)) => (len, self.wait(reply)?),
            };
            reply.expect(FXP_STATUS)?;
            written += len;
            if !progress(written) {
                return Err(stopped());
            }
        }
    }

    fn read_entries(&self, handle: &[u8]) -> io::Result<Vec<DirEntry>> {
        let mut entries = Vec::new();
        loop {
            let reply = self.call(Msg::new(FXP_READDIR).bytes(handle))?;
            let mut body = match reply.expect(FXP_NAME) {
                Ok(body) => body,
                Err(err) if err.kind() == ErrorKind::UnexpectedEof => return Ok(entries),
                Err(err) => return Err(err),
            };
            for _ in 0..body.u32()? {
                let name = body.bytes()?;
                let _long_name = body.bytes()?;
                let attrs = body.attrs()?;
                if name != b"." && name != b".." {
                    let name = crate::sys::os_string(name.to_vec());
                    entries.push(DirEntry { name, attrs });
                }
            }
        }
    }

    /// Sends a request answered by a NAME with one entry, and returns that name.
    fn name(&self, msg: Msg) -> io::Result<PathBuf> {
        let reply = self.call(msg)?;
        let mut body = reply.expect(FXP_NAME)?;
        if body.u32()? == 0 {
            return Err(malformed());
        }
        Ok(PathBuf::from(crate::sys::os_string(body.bytes()?.to_vec())))
    }

    /// Sends a request answered by a HANDLE, and returns the handle.
    fn handle(&self, msg: Msg) -> io::Result<Vec<u8>> {
        Ok(self.call(msg)?.expect(FXP_HANDLE)?.bytes()?.to_vec())
    }

    /// Closes a handle without waiting for the reply: there's nothing to learn from closing
    /// something only read, and not waiting saves a round trip.
    fn release(&self, handle: &[u8]) {
        let _ = self.send(Msg::new(FXP_CLOSE).bytes(handle));
    }

    /// Sends a request answered by a plain STATUS.
    fn ok(&self, msg: Msg) -> io::Result<()> {
        self.call(msg)?.expect(FXP_STATUS)?;
        Ok(())
    }

    /// Starts an extended request, or fails with Unsupported when the server didn't offer it.
    fn extended(&self, name: &str) -> io::Result<Msg> {
        if self
            .extensions
            .iter()
            .any(|offered| offered == name.as_bytes())
        {
            Ok(Msg::new(FXP_EXTENDED).bytes(name.as_bytes()))
        } else {
            let msg = format!("The server doesn't support {name}");
            Err(io::Error::new(ErrorKind::Unsupported, msg))
        }
    }

    /// SFTP v3 has no "already exists" status, so OpenSSH answers with a plain FAILURE.
    /// When `path` is there, that's the reason.
    fn clash(&self, err: io::Error, path: &Path) -> io::Error {
        if err.kind() == ErrorKind::Other && self.lstat(path).is_ok() {
            io::Error::new(ErrorKind::AlreadyExists, "Already exists")
        } else {
            err
        }
    }

    fn call(&self, msg: Msg) -> io::Result<Packet> {
        let reply = self.send(msg)?;
        self.wait(reply)
    }

    /// Sends a request and returns where its reply will arrive.
    fn send(&self, mut msg: Msg) -> io::Result<mpsc::Receiver<Packet>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let len = (msg.0.len() - 4) as u32;
        msg.0[..4].copy_from_slice(&len.to_be_bytes());
        msg.0[5..9].copy_from_slice(&id.to_be_bytes());

        let (tx, rx) = mpsc::channel();
        {
            let mut state = self.state.lock().unwrap();
            if state.closed.is_some() {
                return Err(state.error());
            }
            state.waiting.insert(id, tx);
        }
        let sent = self.stdin.lock().unwrap().write_all(&msg.0);
        if let Err(err) = sent {
            // ssh has gone. Give the reader thread a moment to record why from its stderr.
            let _ = rx.recv_timeout(Duration::from_secs(2));
            let mut state = self.state.lock().unwrap();
            state.close(err.to_string());
            return Err(state.error());
        }
        Ok(rx)
    }

    fn wait(&self, reply: mpsc::Receiver<Packet>) -> io::Result<Packet> {
        // The reader thread drops every sender when the connection ends.
        reply.recv().map_err(|_| self.state.lock().unwrap().error())
    }
}

impl Drop for Session {
    /// Dropping stdin, right after this, tells ssh to hang up. It's reaped on another thread so
    /// dropping never waits for the network.
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let reap = move || child.wait();
            let _ = thread::Builder::new().name("sftp-reap".into()).spawn(reap);
        }
    }
}

/// Whether a `connect(host, false)` error is one that signing in interactively could fix:
/// a password or passphrase is needed, or the host key isn't known yet.
pub fn needs_prompt(err: &io::Error) -> bool {
    let text = err.to_string();
    err.kind() == ErrorKind::ConnectionAborted
        && ["Permission denied", "Host key verification failed"]
            .iter()
            .any(|sign| text.contains(sign))
}

/// What the reader thread shares with callers.
#[derive(Default)]
struct State {
    /// Where to deliver each reply, by request id.
    waiting: HashMap<u32, mpsc::Sender<Packet>>,
    /// Why the connection is gone, once it is.
    closed: Option<String>,
}

impl State {
    /// Marks the connection gone. Dropping the senders wakes everyone waiting.
    fn close(&mut self, why: String) {
        if self.closed.is_none() {
            self.closed = Some(why);
        }
        self.waiting.clear();
    }

    fn error(&self) -> io::Error {
        aborted(self.closed.as_deref().unwrap_or(CLOSED))
    }
}

/// The reader thread: hands each reply to whoever waits for it until the connection ends.
fn deliver(mut stdout: impl Read, state: &Mutex<State>, stderr: Option<&Stderr>) {
    let err = loop {
        match read_packet(&mut stdout) {
            Ok((kind, id, body)) => {
                let waiting = state.lock().unwrap().waiting.remove(&id);
                // Nobody waits when a caller stopped early, like a download at the file's end.
                if let Some(tx) = waiting {
                    let _ = tx.send(Packet { kind, body });
                }
            }
            Err(err) => break err,
        }
    };
    let why = ended(err, stderr).to_string();
    state.lock().unwrap().close(why);
}

/// Sends INIT and reads VERSION. Returns the names of the extensions the server offers.
fn hello(stdin: &mut impl Write, stdout: &mut impl Read) -> io::Result<Vec<Vec<u8>>> {
    // INIT has no request id, only the version we speak.
    stdin.write_all(&[0, 0, 0, 5, FXP_INIT, 0, 0, 0, 3])?;
    let (kind, version, rest) = read_packet(stdout)?;
    if kind != FXP_VERSION {
        return Err(io::Error::new(ErrorKind::InvalidData, NOT_SFTP));
    }
    if version != 3 {
        let msg = format!("The server speaks SFTP version {version}, not 3");
        return Err(io::Error::new(ErrorKind::Unsupported, msg));
    }
    let mut body = Reader(&rest);
    let mut names = Vec::new();
    while !body.0.is_empty() {
        names.push(body.bytes()?.to_vec());
        let _version = body.bytes()?;
    }
    Ok(names)
}

/// Reads one packet: its type, the u32 after it (the request id in every reply, and the
/// version in VERSION) and the rest.
fn read_packet(input: &mut impl Read) -> io::Result<(u8, u32, Vec<u8>)> {
    let mut head = [0; 9];
    input.read_exact(&mut head)?;
    let [l0, l1, l2, l3, kind, i0, i1, i2, i3] = head;
    let len = u32::from_be_bytes([l0, l1, l2, l3]) as usize;
    if !(5..=MAX_PACKET).contains(&len) {
        return Err(io::Error::new(ErrorKind::InvalidData, NOT_SFTP));
    }
    let mut rest = vec![0; len - 5];
    input.read_exact(&mut rest)?;
    Ok((kind, u32::from_be_bytes([i0, i1, i2, i3]), rest))
}

/// The error for a connection that ended with `err`. When ssh hung up, its stderr says why.
fn ended(err: io::Error, stderr: Option<&Stderr>) -> io::Error {
    match err.kind() {
        ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe => {
            let why = stderr.and_then(Stderr::reason);
            aborted(why.as_deref().unwrap_or(CLOSED))
        }
        _ => err,
    }
}

/// Keeps the last lines ssh writes to stderr. Reading it continuously also keeps ssh from
/// blocking on a full pipe.
struct Stderr {
    tail: Arc<Mutex<VecDeque<String>>>,
    /// Disconnects when stderr closes.
    done: mpsc::Receiver<()>,
}

impl Stderr {
    fn drain(pipe: ChildStderr) -> io::Result<Stderr> {
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let (done_tx, done) = mpsc::channel::<()>();
        let lines = Arc::clone(&tail);
        let read = move || {
            let _done = done_tx;
            for line in BufReader::new(pipe).split(b'\n') {
                let Ok(line) = line else { break };
                let mut lines = lines.lock().unwrap();
                if lines.len() == TAIL {
                    lines.pop_front();
                }
                lines.push_back(String::from_utf8_lossy(&line).trim().to_string());
            }
        };
        thread::Builder::new()
            .name("ssh-stderr".into())
            .spawn(read)?;
        Ok(Stderr { tail, done })
    }

    /// The last line that explains a failure, like "Permission denied (publickey).", after
    /// giving ssh a moment to finish writing. Warnings (a host key just added, a key exchange
    /// that isn't post-quantum) don't explain anything.
    fn reason(&self) -> Option<String> {
        let _ = self.done.recv_timeout(Duration::from_secs(1));
        let tail = self.tail.lock().unwrap();
        let meaningful = |line: &&String| {
            !line.is_empty() && !line.starts_with("Warning:") && !line.starts_with("**")
        };
        tail.iter().rev().find(meaningful).cloned()
    }
}

/// A request being built. `Session::send` fills in the length and request id at the front.
struct Msg(Vec<u8>);

impl Msg {
    fn new(kind: u8) -> Msg {
        let mut buf = vec![0; 9];
        buf[4] = kind;
        Msg(buf)
    }

    fn u32(mut self, n: u32) -> Msg {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }

    fn u64(mut self, n: u64) -> Msg {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }

    /// An SFTP string: a length, then that many bytes.
    fn bytes(self, bytes: &[u8]) -> Msg {
        let mut msg = self.u32(bytes.len() as u32);
        msg.0.extend_from_slice(bytes);
        msg
    }

    fn path(self, path: &Path) -> Msg {
        self.bytes(&crate::remote::slashes(path))
    }

    fn attrs(self, attrs: &Attrs) -> Msg {
        let owner = attrs.uid.zip(attrs.gid);
        let times = attrs.atime.zip(attrs.mtime);
        let mut flags = 0;
        if attrs.size.is_some() {
            flags |= ATTR_SIZE;
        }
        if owner.is_some() {
            flags |= ATTR_UIDGID;
        }
        if attrs.perm.is_some() {
            flags |= ATTR_PERMISSIONS;
        }
        if times.is_some() {
            flags |= ATTR_ACMODTIME;
        }
        let mut msg = self.u32(flags);
        if let Some(size) = attrs.size {
            msg = msg.u64(size);
        }
        if let Some((uid, gid)) = owner {
            msg = msg.u32(uid).u32(gid);
        }
        if let Some(perm) = attrs.perm {
            msg = msg.u32(perm);
        }
        if let Some((atime, mtime)) = times {
            msg = msg.u32(atime).u32(mtime);
        }
        msg
    }
}

/// A reply, without its request id.
struct Packet {
    kind: u8,
    body: Vec<u8>,
}

impl Packet {
    /// The body of a reply of type `kind`. A STATUS other than OK becomes its error, and the
    /// end of a file or folder (SSH_FX_EOF) becomes UnexpectedEof.
    fn expect(&self, kind: u8) -> io::Result<Reader<'_>> {
        let mut body = Reader(&self.body);
        if self.kind == FXP_STATUS {
            let code = body.u32()?;
            if code != FX_OK {
                return Err(status_error(code, body.bytes().unwrap_or_default()));
            }
        }
        if self.kind == kind {
            Ok(body)
        } else {
            Err(malformed())
        }
    }
}

/// Reads the fields of a reply. Running out of bytes is an error, never a panic.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let buf: &'a [u8] = self.0;
        let (head, rest) = buf.split_first_chunk().ok_or_else(malformed)?;
        self.0 = rest;
        Ok(*head)
    }

    fn u32(&mut self) -> io::Result<u32> {
        self.array().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> io::Result<u64> {
        self.array().map(u64::from_be_bytes)
    }

    /// An SFTP string: a length, then that many bytes.
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let len = self.u32()? as usize;
        let buf: &'a [u8] = self.0;
        let (head, rest) = buf.split_at_checked(len).ok_or_else(malformed)?;
        self.0 = rest;
        Ok(head)
    }

    fn attrs(&mut self) -> io::Result<Attrs> {
        let flags = self.u32()?;
        let mut attrs = Attrs::default();
        if flags & ATTR_SIZE != 0 {
            attrs.size = Some(self.u64()?);
        }
        if flags & ATTR_UIDGID != 0 {
            attrs.uid = Some(self.u32()?);
            attrs.gid = Some(self.u32()?);
        }
        if flags & ATTR_PERMISSIONS != 0 {
            attrs.perm = Some(self.u32()?);
        }
        if flags & ATTR_ACMODTIME != 0 {
            attrs.atime = Some(self.u32()?);
            attrs.mtime = Some(self.u32()?);
        }
        if flags & ATTR_EXTENDED != 0 {
            for _ in 0..self.u32()? {
                let _name = self.bytes()?;
                let _value = self.bytes()?;
            }
        }
        Ok(attrs)
    }
}

/// Bytes per READ or WRITE, given a limit from limits@openssh.com, where 0 means unknown.
fn chunk(limit: u64) -> u32 {
    match limit {
        0 => CHUNK,
        _ => limit.min(MAX_CHUNK.into()) as u32,
    }
}

/// How many READs or WRITEs of `chunk` bytes to keep in flight. The cap is for a server with a
/// tiny limit, which shouldn't get a flood of requests.
fn in_flight(chunk: u32) -> usize {
    (IN_FLIGHT / chunk as usize).clamp(1, 1024)
}

fn status_error(code: u32, message: &[u8]) -> io::Error {
    let (kind, fallback) = match code {
        FX_EOF => (ErrorKind::UnexpectedEof, "End of file"),
        FX_NO_SUCH_FILE => (ErrorKind::NotFound, "No such file"),
        FX_PERMISSION_DENIED => (ErrorKind::PermissionDenied, "Permission denied"),
        FX_BAD_MESSAGE => (ErrorKind::InvalidData, "Bad message"),
        FX_NO_CONNECTION | FX_CONNECTION_LOST => (ErrorKind::ConnectionAborted, CLOSED),
        FX_OP_UNSUPPORTED => (ErrorKind::Unsupported, "Not supported"),
        _ => (ErrorKind::Other, "Failed"),
    };
    let message = String::from_utf8_lossy(message).trim().to_string();
    match message.is_empty() {
        true => io::Error::new(kind, fallback),
        false => io::Error::new(kind, message),
    }
}

fn aborted(why: &str) -> io::Error {
    io::Error::new(ErrorKind::ConnectionAborted, why.to_string())
}

fn malformed() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "The server sent a malformed reply")
}

fn stopped() -> io::Error {
    io::Error::new(ErrorKind::Interrupted, "Stopped.")
}

/// Each test needs `sftp-server` or `sh`, so they run on macOS and Linux.
#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::*;
    use crate::fsops::tests::TempDir;

    /// A session with a local sftp-server working in a fresh temp folder, or None on a
    /// machine without one.
    fn server() -> Option<(Session, TempDir)> {
        let servers = [
            "/usr/libexec/sftp-server",
            "/usr/lib/openssh/sftp-server",
            "/usr/lib/ssh/sftp-server",
        ];
        let Some(server) = servers.into_iter().find(|path| Path::new(path).exists()) else {
            eprintln!("No sftp-server on this machine, so the SFTP tests are skipped.");
            return None;
        };
        let tmp = TempDir::new();
        let mut command = Command::new(server);
        command.current_dir(tmp.path());
        Some((Session::start(command).unwrap(), tmp))
    }

    /// Bytes that differ along the file, so data in the wrong order shows.
    fn noise(len: usize) -> Vec<u8> {
        let mut x = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        };
        (0..len).map(|_| next()).collect()
    }

    fn sorted_names(entries: &[DirEntry]) -> Vec<String> {
        let mut names: Vec<_> = entries
            .iter()
            .map(|e| e.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn upload_and_download_round_trip() {
        let Some((session, tmp)) = server() else {
            return;
        };
        let data = noise(3 * 1024 * 1024 + 123);
        let big = Path::new("big.bin");

        let mut calls = 0;
        let sent = session
            .upload(&mut &data[..], big, 0o640, &mut |_| {
                calls += 1;
                true
            })
            .unwrap();
        assert_eq!(sent, data.len() as u64);
        assert!(calls > 1);
        assert_eq!(fs::read(tmp.path().join(big)).unwrap(), data);
        let mode = fs::metadata(tmp.path().join(big)).unwrap().mode();
        assert_eq!(mode & 0o777, 0o640);

        let mut out = Vec::new();
        let mut last = 0;
        let got = session
            .download(big, &mut out, None, &mut |n| {
                last = n;
                true
            })
            .unwrap();
        assert_eq!(got, data.len() as u64);
        assert_eq!(last, got);
        assert!(out == data);

        let mut start = Vec::new();
        let got = session
            .download(big, &mut start, Some(100_000), &mut |_| true)
            .unwrap();
        assert_eq!(got, 100_000);
        assert_eq!(start, data[..100_000]);

        // Never overwrites.
        let err = session
            .upload(&mut &b"new"[..], big, 0o640, &mut |_| true)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(tmp.path().join(big)).unwrap(), data);
    }

    #[test]
    fn stopping_an_upload_removes_the_partial_file() {
        let Some((session, tmp)) = server() else {
            return;
        };
        let data = noise(2 * 1024 * 1024);
        let path = Path::new("part.bin");
        let err = session
            .upload(&mut &data[..], path, 0o644, &mut |_| false)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Interrupted);
        assert!(fs::symlink_metadata(tmp.path().join(path)).is_err());
    }

    #[test]
    fn lists_folders_files_and_symlinks() {
        let Some((session, tmp)) = server() else {
            return;
        };
        let dir = tmp.path();
        fs::create_dir(dir.join("d")).unwrap();
        fs::write(dir.join("f.txt"), "hello").unwrap();
        session.symlink(Path::new("f.txt"), Path::new("l")).unwrap();
        // The target went where OpenSSH expects it.
        assert_eq!(fs::read_link(dir.join("l")).unwrap(), Path::new("f.txt"));
        assert_eq!(
            session.read_link(Path::new("l")).unwrap(),
            Path::new("f.txt")
        );

        let mut entries = session.read_dir(Path::new(".")).unwrap();
        assert_eq!(sorted_names(&entries), ["d", "f.txt", "l"]);
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let [d, f, l] = &entries[..] else {
            unreachable!()
        };
        assert!(d.attrs.is_dir() && !d.attrs.is_file());
        assert!(f.attrs.is_file() && f.attrs.size == Some(5));
        assert!(l.attrs.is_symlink());

        assert!(session.lstat(Path::new("l")).unwrap().is_symlink());
        assert!(session.stat(Path::new("l")).unwrap().is_file());
    }

    #[test]
    fn renames_without_overwriting_unless_asked() {
        let Some((session, tmp)) = server() else {
            return;
        };
        let dir = tmp.path();
        fs::write(dir.join("a"), "new").unwrap();
        fs::write(dir.join("b"), "old").unwrap();

        session.rename(Path::new("a"), Path::new("c")).unwrap();
        let err = session.rename(Path::new("c"), Path::new("b")).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), "old");

        session
            .posix_rename(Path::new("c"), Path::new("b"))
            .unwrap();
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), "new");
        assert!(!dir.join("c").exists());
    }

    #[test]
    fn makes_and_removes_folders_and_files() {
        let Some((session, tmp)) = server() else {
            return;
        };
        let dir = tmp.path();
        session.mkdir(Path::new("d"), 0o750).unwrap();
        assert_eq!(fs::metadata(dir.join("d")).unwrap().mode() & 0o777, 0o750);
        let again = session.mkdir(Path::new("d"), 0o750).unwrap_err();
        assert_eq!(again.kind(), ErrorKind::AlreadyExists);
        session.rmdir(Path::new("d")).unwrap();
        assert!(!dir.join("d").exists());

        fs::write(dir.join("f"), "x").unwrap();
        session.remove(Path::new("f")).unwrap();
        assert!(!dir.join("f").exists());
    }

    #[test]
    fn missing_paths_are_not_found() {
        let Some((session, _tmp)) = server() else {
            return;
        };
        let missing = Path::new("missing");
        assert_eq!(
            session.stat(missing).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            session.read_dir(missing).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            session.remove(missing).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        let err = session
            .download(missing, &mut Vec::new(), None, &mut |_| true)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
    }

    #[test]
    fn setstat_changes_only_what_is_given() {
        let Some((session, tmp)) = server() else {
            return;
        };
        let file = tmp.path().join("f");
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let before = fs::metadata(&file).unwrap();

        let attrs = Attrs {
            mtime: Some(1_000_000_000),
            ..Attrs::default()
        };
        session.setstat(Path::new("f"), &attrs).unwrap();
        let after = fs::metadata(&file).unwrap();
        assert_eq!(after.mtime(), 1_000_000_000);
        assert_eq!(after.atime(), before.atime());
        assert_eq!(after.mode(), before.mode());
        let modified = session.stat(Path::new("f")).unwrap().modified();
        assert_eq!(
            modified,
            Some(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        );
    }

    #[test]
    fn realpath_and_free_space() {
        let Some((session, tmp)) = server() else {
            return;
        };
        let home = session.realpath(Path::new(".")).unwrap();
        assert_eq!(home, fs::canonicalize(tmp.path()).unwrap());
        assert!(session.free_space(Path::new(".")).unwrap() > 0);
    }

    #[test]
    fn a_dead_connection_fails_every_call() {
        let Some((mut session, _tmp)) = server() else {
            return;
        };
        assert!(session.is_open());
        let child = session.child.as_mut().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();

        let err = session.stat(Path::new(".")).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ConnectionAborted);
        assert!(!session.is_open());
        let err = session.read_dir(Path::new(".")).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ConnectionAborted);
    }

    #[test]
    fn a_failed_handshake_says_why() {
        // How ssh fails a sign-in: the reason, then maybe a warning.
        let mut ssh = Command::new("sh");
        ssh.args([
            "-c",
            "echo 'me@box: Permission denied (publickey).' >&2; \
             echo '** WARNING: connection is not using a post-quantum key exchange' >&2; \
             exit 255",
        ])
        .stderr(Stdio::piped());
        let Err(err) = Session::start(ssh) else {
            panic!("connected")
        };
        assert_eq!(err.kind(), ErrorKind::ConnectionAborted);
        assert_eq!(err.to_string(), "me@box: Permission denied (publickey).");
        assert!(needs_prompt(&err));

        // A login that prints a greeting.
        let mut chatty = Command::new("sh");
        chatty.args(["-c", "echo 'Welcome to box!'; cat >/dev/null"]);
        let Err(err) = Session::start(chatty) else {
            panic!("connected")
        };
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        assert!(!needs_prompt(&err));
    }
}
