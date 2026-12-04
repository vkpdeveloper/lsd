//! Windows calls that std does not wrap.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{FILETIME, HANDLE, LocalFree, SYSTEMTIME, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandle,
    GetLogicalDrives, GetVolumeInformationW, GetVolumePathNameW, MoveFileExW,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
};
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_VIRTUAL_TERMINAL_INPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, INPUT_RECORD, KEY_EVENT,
    ReadConsoleInputW, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::System::SystemServices::FILE_NAMED_STREAMS;
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken,
    WaitForSingleObject,
};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
    TzSpecificLocalTimeToSystemTimeEx,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_REMOVABLE};
use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_sys::core::{BOOL, GUID};

pub use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_Music, FOLDERID_Pictures, FOLDERID_RoamingAppData, FOLDERID_Videos,
};

/// `s` as a NUL-terminated UTF-16 string.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// A NUL-terminated UTF-16 string Windows handed back.
///
/// # Safety
/// `p` must point to a NUL-terminated UTF-16 string.
unsafe fn from_wide(p: *const u16) -> OsString {
    let mut len = 0;
    // SAFETY: the caller promises a NUL before the end of the allocation.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    OsString::from_wide(unsafe { std::slice::from_raw_parts(p, len) })
}

/// The first `len` units of `buf`, up to a NUL.
fn from_buf(buf: &[u16]) -> OsString {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end])
}

/// A folder Windows keeps for the user, like Downloads or AppData, wherever
/// the user moved it.
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut path = std::ptr::null_mut();
    // SAFETY: Windows allocates the string, which CoTaskMemFree frees, even
    // when the call fails.
    let found = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut path) } >= 0;
    let folder = (found && !path.is_null()).then(|| PathBuf::from(unsafe { from_wide(path) }));
    unsafe { CoTaskMemFree(path.cast()) };
    folder.filter(|dir| dir.is_absolute())
}

/// Which file `path` is, whatever the path or hard link: the volume's serial
/// number and the file's index on it. A link is itself, not what it points to.
pub fn file_id(path: &Path) -> Option<(u32, u64)> {
    // Backup semantics open folders too. No access is needed to ask.
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    // SAFETY: a plain struct filled in by the call.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle(&file), &mut info) } != 0;
    ok.then(|| {
        let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        (info.dwVolumeSerialNumber, index)
    })
}

fn handle(file: &File) -> HANDLE {
    file.as_raw_handle()
}

/// The drive Windows runs from, like `C:\`.
pub fn system_root() -> Option<PathBuf> {
    let mut root = std::env::var_os("SystemDrive")?;
    root.push("\\");
    Some(root.into())
}

/// The top of the volume `path` is on: a drive like `C:\`, or a folder
/// another disk is mounted on.
pub fn volume_root(path: &Path) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: the buffer's length is passed with it.
    let ok = unsafe { GetVolumePathNameW(wide(path).as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    (ok != 0).then(|| PathBuf::from(from_buf(&buf)))
}

/// Whether the disk `path` is on keeps named streams beside a file's data,
/// as NTFS does and FAT doesn't.
pub fn named_streams(path: &Path) -> bool {
    let Some(root) = volume_root(path) else {
        return false;
    };
    let mut flags = 0;
    // SAFETY: a NUL-terminated path and one out pointer; the rest may be null.
    let ok = unsafe {
        GetVolumeInformationW(
            wide(&root).as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    ok != 0 && flags & FILE_NAMED_STREAMS != 0
}

/// (total, free to this user) bytes on the volume holding `path`.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: plain out pointers; the last one may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide(path).as_ptr(),
            &mut free,
            &mut total,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some((total, free))
}

/// A drive in Explorer's "This PC".
pub struct Drive {
    /// Like `C:\`.
    pub root: PathBuf,
    /// "Local Disk (C:)", or the drive's own name, like "Data (D:)".
    pub name: String,
}

/// The drives with something in them, in letter order. Network drives and
/// empty card readers are left out: asking them can hang for seconds.
pub fn drives() -> Vec<Drive> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = char::from(b'A' + i);
            let root = PathBuf::from(format!("{letter}:\\"));
            let root_w = wide(&root);
            // SAFETY: a NUL-terminated path.
            let kind = unsafe { GetDriveTypeW(root_w.as_ptr()) };
            if ![DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_CDROM].contains(&kind) {
                return None;
            }
            let mut label = [0u16; 261];
            // SAFETY: the label buffer's length is passed with it; the rest
            // may be null. Fails for an empty drive, which is left out.
            let ok = unsafe {
                GetVolumeInformationW(
                    root_w.as_ptr(),
                    label.as_mut_ptr(),
                    label.len() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                )
            };
            if ok == 0 {
                return None;
            }
            let label = from_buf(&label).to_string_lossy().into_owned();
            let label = if !label.is_empty() {
                label
            } else if kind == DRIVE_FIXED {
                "Local Disk".into()
            } else {
                "Drive".into()
            };
            Some(Drive {
                name: format!("{label} ({letter}:)"),
                root,
            })
        })
        .collect()
}

/// Makes `dir`, a folder only this user, the system and administrators can
/// open, as Explorer makes a user's folder in a Recycle Bin. Nothing is
/// inherited from the drive, where every user may look.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let sid = user_sid().ok_or_else(|| io::Error::other("Who is signed in is unknown."))?;
    let sddl = wide(format!(
        "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
    ));
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: a NUL-terminated string in; Windows allocates the descriptor,
    // freed with LocalFree.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: a NUL-terminated path and the attributes made above.
    let made = unsafe { CreateDirectoryW(wide(dir).as_ptr(), &attrs) } != 0;
    let err = io::Error::last_os_error();
    unsafe { LocalFree(descriptor) };
    if made { Ok(()) } else { Err(err) }
}

/// Renames `from` to `to`, failing if `to` exists. Never copies: a move to
/// another volume fails with `CrossesDevices`.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    // SAFETY: two NUL-terminated paths. No flags: no replacing, no copying.
    let ok = unsafe { MoveFileExW(wide(from).as_ptr(), wide(to).as_ptr(), 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Opens `path` with its app, as a double click in Explorer does. Folders
/// open in Explorer.
pub fn shell_open(path: &Path) -> io::Result<()> {
    // Shell extensions may use COM, which wants a single-threaded apartment.
    // SAFETY: initializing COM on this thread; a second call is harmless.
    unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let verb = wide("open");
    // SAFETY: NUL-terminated strings, or null for the ones left out.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide(path).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Anything above 32 is success; below is an error code.
    if result as usize > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Windows could not open it (error {}).",
            result as usize
        )))
    }
}

/// Lets stdout and stderr take escape sequences (colors, links, pictures)
/// when they are a console. Windows Terminal takes them anyway; the classic
/// console needs asking.
pub fn enable_vt() {
    for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: standard handles; a failed call changes nothing.
        unsafe {
            let h = GetStdHandle(which);
            let mut mode: CONSOLE_MODE = 0;
            if GetConsoleMode(h, &mut mode) != 0 {
                SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
    }
}

/// Writes `request` to the console and collects the reply until a DA1
/// answer arrives (`done`) or `timeout` passes. The console's input is put
/// in VT mode meanwhile, so the terminal's answers arrive as text, then put
/// back.
pub fn query_console(
    request: &[u8],
    timeout: Duration,
    done: impl Fn(&str) -> bool,
) -> Option<String> {
    let input = OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
        .ok()?;
    let mut output = OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
        .ok()?;
    let (inp, out) = (handle(&input), handle(&output));
    let (mut in_mode, mut out_mode): (CONSOLE_MODE, CONSOLE_MODE) = (0, 0);
    // SAFETY: console handles we own for this scope.
    if unsafe { GetConsoleMode(inp, &mut in_mode) == 0 || GetConsoleMode(out, &mut out_mode) == 0 }
    {
        return None;
    }
    unsafe {
        SetConsoleMode(inp, ENABLE_VIRTUAL_TERMINAL_INPUT);
        SetConsoleMode(out, out_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
    }
    let mut reply = Vec::new();
    if output
        .write_all(request)
        .and_then(|()| output.flush())
        .is_ok()
    {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // SAFETY: waits on a handle we own.
            if left.is_zero()
                || unsafe { WaitForSingleObject(inp, left.as_millis().max(1) as u32) }
                    != WAIT_OBJECT_0
            {
                break;
            }
            // SAFETY: an array of plain records, with its length.
            let mut records: [INPUT_RECORD; 64] = unsafe { std::mem::zeroed() };
            let mut read = 0;
            if unsafe {
                ReadConsoleInputW(inp, records.as_mut_ptr(), records.len() as u32, &mut read)
            } == 0
            {
                break;
            }
            for record in &records[..read as usize] {
                if u32::from(record.EventType) != KEY_EVENT {
                    continue;
                }
                // SAFETY: EventType says which member of the union is set.
                let key = unsafe { record.Event.KeyEvent };
                let unit = unsafe { key.uChar.UnicodeChar };
                if key.bKeyDown != 0 && unit != 0 {
                    reply.push(unit);
                }
            }
            if done(&String::from_utf16_lossy(&reply)) {
                break;
            }
        }
    }
    unsafe {
        SetConsoleMode(inp, in_mode);
        SetConsoleMode(out, out_mode);
    }
    Some(String::from_utf16_lossy(&reply))
}

/// Whether Ctrl-C or Ctrl-Break came since [`survive_ctrl_c`] was turned on.
static CTRL_C: AtomicBool = AtomicBool::new(false);

/// While on, Ctrl-C and Ctrl-Break end the program lsd ran in the console,
/// not lsd. A handler that takes them, rather than ignoring them, which the
/// program would inherit.
pub fn survive_ctrl_c(on: bool) {
    unsafe extern "system" fn taken(event: u32) -> BOOL {
        let ctrl_c = event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT;
        if ctrl_c {
            CTRL_C.store(true, Ordering::Relaxed);
        }
        BOOL::from(ctrl_c)
    }
    CTRL_C.store(false, Ordering::Relaxed);
    // SAFETY: the handler only compares its argument and sets a flag.
    unsafe { SetConsoleCtrlHandler(Some(taken), on.into()) };
}

/// Whether Ctrl-C or Ctrl-Break came while [`survive_ctrl_c`] was on.
/// Windows PowerShell can end with 0 when Ctrl-C stops a script, so the exit
/// code can't tell.
pub fn ctrl_c_came() -> bool {
    CTRL_C.load(Ordering::Relaxed)
}

/// Windows' version, like "10.0.26100". Asked of the kernel, which never
/// pretends to be an older version for compatibility.
pub fn os_version() -> Option<String> {
    // SAFETY: the struct's size goes in its first field, as the call wants.
    let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
    let status = unsafe { windows_sys::Wdk::System::SystemServices::RtlGetVersion(&mut info) };
    (status >= 0).then(|| {
        format!(
            "{}.{}.{}",
            info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
        )
    })
}

/// Fills `buf` from the system's random number generator.
pub fn random(buf: &mut [u8]) -> bool {
    // SAFETY: the buffer's length is passed with it.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    status >= 0
}

/// The signed-in user's security id, like "S-1-5-21-...-1001". Each user's
/// Recycle Bin is a folder named after it.
pub fn user_sid() -> Option<String> {
    let mut token = std::ptr::null_mut();
    // SAFETY: the pseudo handle for this process never needs closing.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = Owned(token);
    let mut buf = vec![0u64; 64];
    let mut len = 0;
    // SAFETY: the buffer's byte length is passed with it; u64s keep it aligned.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: the call wrote a TOKEN_USER at the start of the buffer.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    let mut text = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 {
        return None;
    }
    // SAFETY: Windows allocated a NUL-terminated string, freed with LocalFree.
    let sid = unsafe { from_wide(text) }.into_string().ok();
    unsafe { LocalFree(text.cast()) };
    sid
}

/// Process flags for a program started in the background: no console window
/// of its own, and Ctrl-C in lsd's console never reaches it.
pub const DETACHED: u32 = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;

/// Every running process: its id and the program it runs. That is the full
/// path for every program of this user, even one run as administrator, and
/// only the file name for other users' programs and protected system ones.
/// None when the list can't be read: it always holds at least the system.
pub fn processes() -> Option<Vec<(u32, PathBuf)>> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return None;
    }
    let snapshot = Owned(snapshot);
    // SAFETY: plain data, valid zeroed.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    if unsafe { Process32FirstW(snapshot.0, &mut entry) } == 0 {
        return None;
    }
    let mut found = Vec::new();
    loop {
        let pid = entry.th32ProcessID;
        let path = process_path(pid).unwrap_or_else(|| {
            let name = &entry.szExeFile;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            OsString::from_wide(&name[..len]).into()
        });
        found.push((pid, path));
        if unsafe { Process32NextW(snapshot.0, &mut entry) } == 0 {
            break;
        }
    }
    Some(found)
}

fn process_path(pid: u32) -> Option<PathBuf> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let process = Owned(process);
    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
    } != 0;
    ok.then(|| OsString::from_wide(&buf[..len as usize]).into())
}

/// A handle closed when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this struct owns.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// 100 ns ticks between 1601, where Windows counts from, and 1970.
const EPOCH_DIFF: u64 = 116_444_736_000_000_000;

pub fn filetime(t: SystemTime) -> Option<FILETIME> {
    let ticks = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => EPOCH_DIFF.checked_add(u64::try_from(d.as_nanos() / 100).ok()?)?,
        Err(e) => EPOCH_DIFF.checked_sub(u64::try_from(e.duration().as_nanos() / 100).ok()?)?,
    };
    Some(FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    })
}

/// `t` on the wall clock here, with the daylight saving rules of its year.
pub fn local_time(t: SystemTime) -> Option<SYSTEMTIME> {
    let ft = filetime(t)?;
    // SAFETY: plain structs; a null zone means the current one.
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) != 0
    };
    ok.then_some(local)
}

/// The moment a wall-clock time here stands for.
pub fn from_local_time(local: &SYSTEMTIME) -> Option<SystemTime> {
    // SAFETY: plain structs; a null zone means the current one.
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut ft: FILETIME = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        TzSpecificLocalTimeToSystemTimeEx(std::ptr::null(), local, &mut utc) != 0
            && SystemTimeToFileTime(&utc, &mut ft) != 0
    };
    if !ok {
        return None;
    }
    let ticks = u64::from(ft.dwHighDateTime) << 32 | u64::from(ft.dwLowDateTime);
    let since_1970 = ticks.checked_sub(EPOCH_DIFF)?;
    Some(UNIX_EPOCH + Duration::from_nanos(since_1970) * 100)
}
