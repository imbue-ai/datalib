//! The Windows hold, which needs no administrator. Two of Windows' own
//! mechanisms, by what the process may reach:
//!
//! - **`network = "none"`**: an AppContainer that holds one capability, a
//!   SID of the library's own ([`key`]). The Windows firewall refuses it
//!   every connection, loopback's included, and the name resolver; and it
//!   reads and writes only what is given to that SID.
//! - **`network = "any"`**: an integrity level just under the one a
//!   person's programs run at. It reads what the person can, and writes
//!   only what is labelled for it.
//!
//! Both are put on a process as it is created, which `std` cannot do, so
//! the command runs under `datalib-sandbox-exec.exe`, as on a mac it runs
//! under `sandbox-exec`.
//!
//! What a held process may write carries the "low" integrity label, for
//! both kinds: a process in a container cannot create a file in a folder
//! whose label is above its own level, which is low. Any other low
//! process of the same person may then write there too.
//!
//! Windows tells no unprivileged program what it refused, so nothing is
//! reported: the refused call fails with "Access is denied (os error 5)".
//! `docs/dev/windows.md` has the measurements.

use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{LocalFree, ERROR_ALREADY_EXISTS, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW,
    EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SDDL_REVISION_1, SE_FILE_OBJECT,
    TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    EqualSid, FreeSid, GetAce, GetSecurityDescriptorSacl, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, NO_INHERITANCE,
    NO_PROPAGATE_INHERIT_ACE, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID,
    SYSTEM_MANDATORY_LABEL_ACE,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;

use super::plan::{plan, Give, Tree};
use super::{Limits, Outer, Report};
use datalib_config::Network;

/// Beside the program that holds: `src/bin/sandbox_exec.rs`.
const LAUNCHER: &str = "datalib-sandbox-exec.exe";

/// `ACCESS_ALLOWED_ACE_TYPE` and `SYSTEM_MANDATORY_LABEL_ACE_TYPE`.
const ALLOWED: u8 = 0;
const LABEL: u8 = 0x11;

const READ: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
const WRITE: u32 = READ | FILE_GENERIC_WRITE | DELETE;

const LOW: u32 = 0x1000;
const MEDIUM: u32 = 0x2000;

pub(super) struct Hold {
    launcher: PathBuf,
    /// For a process with no network.
    container: Option<Container>,
    temp: PathBuf,
}

struct Container {
    name: String,
    sid: Sid,
    key: String,
}

impl Hold {
    pub(super) fn new(limits: &Limits, _outer: Outer) -> Result<Option<Hold>> {
        let writes = &limits.writes;
        let program = std::env::current_exe()?;
        let launcher = program.with_file_name(LAUNCHER);
        if !launcher.is_file() {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!(
                    "{} is not there; it starts every held process",
                    launcher.display()
                ),
            ));
        }
        let name = container_name(&writes.who);
        let temp = std::env::temp_dir().join(&name);
        let _turn = turn()?;
        let container = match limits.network {
            Network::Any => None,
            Network::None => {
                let (sid, key) = (container_sid(&name)?, key(&name));
                Some(Container { name, sid, key })
            }
        };
        let mut writes = writes.clone();
        writes.allowed.push(super::real_path(&temp));
        let mut readable = vec![super::real_path(program.parent().unwrap_or(Path::new(".")))];
        readable.extend(datalib_runtime::models::models_dir().map(|d| super::real_path(&d)));
        for dir in &writes.allowed {
            std::fs::create_dir_all(dir)
                .map_err(|e| Error::new(e.kind(), format!("make {}: {e}", dir.display())))?;
        }
        let key = container
            .as_ref()
            .map(|c| LocalSid::parse(&c.key))
            .transpose()?;
        put_all(plan(&writes, &readable, &Disk)?, key.as_ref())?;
        Ok(Some(Hold {
            launcher,
            container,
            temp,
        }))
    }

    pub(super) fn argv(&self, program: OsString, args: Vec<OsString>) -> (OsString, Vec<OsString>) {
        let mut wrapped = match &self.container {
            Some(c) => vec!["container".into(), (&c.name).into(), (&c.key).into()],
            None => vec!["level".into()],
        };
        wrapped.push(program);
        wrapped.extend(args);
        (self.launcher.clone().into_os_string(), wrapped)
    }

    /// The person's own temp folder is every program's: a held process
    /// gets one of its library's.
    pub(super) fn apply(&self, cmd: &mut std::process::Command) {
        cmd.env("TEMP", &self.temp).env("TMP", &self.temp);
    }

    /// Where a program outside reaches the pipe the held process calls
    /// `\\.\pipe\LOCAL\<name>`: a container has pipe names of its own.
    pub(super) fn pipe(&self, name: &str) -> Result<OsString> {
        let Some(Container { sid, .. }) = &self.container else {
            return Ok(super::own_pipe(name));
        };
        let mut session = 0;
        // Safety: writes one number, which outlives the call.
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
            return Err(Error::last_os_error());
        }
        let sid = sid.text()?;
        Ok(format!(r"\\.\pipe\Sessions\{session}\AppContainerNamedObjects\{sid}\{name}").into())
    }

    pub(super) fn watch(self, _report: Report) -> Result<Watch> {
        Ok(Watch)
    }
}

pub(super) struct Watch;

/// A container per library and kind of process, so one library's steps
/// read nothing of another's. At most 64 characters.
fn container_name(who: &str) -> String {
    let hash = blake3::hash(who.as_bytes()).to_hex();
    format!("datalib.{}", &hash[..32])
}

/// The capability a library's containers hold, which its files are given
/// to. Not the container's own SID: Windows refuses a process below medium
/// integrity, as one with the network is, every file with an entry for one.
/// Spelled as Windows spells a capability it derives from a name.
fn key(container: &str) -> String {
    blake3::hash(container.as_bytes())
        .as_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|part| u32::from_le_bytes(*part))
        .fold("S-1-15-3-1024".to_string(), |sid, n| format!("{sid}-{n}"))
}

/// Held while permissions are read, added to and written back, and while
/// a container is made: the server and the runner each do both, for the
/// same files, and one would undo what the other wrote.
fn turn() -> Result<File> {
    let path = std::env::temp_dir().join("datalib-sandbox.lock");
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    lock.lock()?;
    Ok(lock)
}

struct Disk;

impl Tree for Disk {
    fn children(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        std::fs::read_dir(dir)?
            .map(|entry| entry.map(|e| e.path()))
            .collect()
    }
}

struct Sid(PSID);

// Safety: a SID is bytes nothing writes to after it is made.
unsafe impl Send for Sid {}
unsafe impl Sync for Sid {}

impl Sid {
    fn text(&self) -> Result<String> {
        let mut text = null_mut();
        // Safety: a valid SID, and a string Windows allocates and we free.
        unsafe {
            if ConvertSidToStringSidW(self.0, &mut text) == 0 {
                return Err(Error::last_os_error());
            }
            let len = (0..).take_while(|i| *text.add(*i) != 0).count();
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text as HLOCAL);
            Ok(out)
        }
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // Safety: from one of the two calls in `container_sid`, freed once.
        unsafe { FreeSid(self.0) };
    }
}

/// The SID of the container `name`, made on this account if it is not
/// there. Windows starts no process in one that was never made.
fn container_sid(name: &str) -> Result<Sid> {
    let name = wide(name);
    let mut sid = null_mut();
    // Safety: every string ends in a NUL and outlives the call.
    let made = unsafe {
        CreateAppContainerProfile(
            name.as_ptr(),
            name.as_ptr(),
            name.as_ptr(),
            null(),
            0,
            &mut sid,
        )
    };
    let already = 0x8007_0000 | ERROR_ALREADY_EXISTS;
    let result = if made as u32 == already {
        // Safety: as above.
        unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) }
    } else {
        made
    };
    if result < 0 {
        return Err(Error::other(format!(
            "make an AppContainer for this library: HRESULT {result:#x}"
        )));
    }
    Ok(Sid(sid))
}

fn put_all(gives: Vec<(PathBuf, Give)>, key: Option<&LocalSid>) -> Result<()> {
    for (path, give) in gives {
        match put(&path, give, key) {
            // Gone since the folder was listed, as a store's journal is.
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(Error::new(e.kind(), format!("{}: {e}", path.display()))),
            Ok(()) => {}
        }
    }
    Ok(())
}

/// Leaves `path` as `give` says. Each part is written only where it is
/// not so already: writing one on a folder rewrites everything under it.
fn put(path: &Path, give: Give, key: Option<&LocalSid>) -> Result<()> {
    let whole = if path.is_dir() {
        OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
    } else {
        NO_INHERITANCE
    };
    match give {
        Give::Write => label(path, LOW, "NW", whole != NO_INHERITANCE)?,
        Give::Nothing if path.exists() => label(path, MEDIUM, "NWNR", false)?,
        _ => {}
    }
    let Some(key) = key else { return Ok(()) };
    let (mask, inherit) = match give {
        Give::Write => (WRITE, whole),
        Give::Read => (READ, whole),
        Give::List => (READ, OBJECT_INHERIT_ACE | NO_PROPAGATE_INHERIT_ACE),
        Give::Names => (READ, NO_INHERITANCE),
        Give::Nothing => return Ok(()),
    };
    // A models folder nothing was downloaded to yet.
    if give == Give::Read && !path.exists() {
        return Ok(());
    }
    grant(path, key, mask, inherit)
}

/// A file's or folder's security, as Windows allocated it.
struct Security {
    all: PSECURITY_DESCRIPTOR,
    acl: *mut ACL,
}

impl Security {
    fn read(path: &[u16], part: u32) -> Result<Security> {
        let (mut all, mut acl) = (null_mut(), null_mut());
        let (dacl, sacl) = match part {
            DACL_SECURITY_INFORMATION => (&mut acl as *mut _, null_mut()),
            _ => (null_mut(), &mut acl as *mut _),
        };
        // Safety: the path ends in a NUL; what is returned is freed in `drop`.
        check(unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                part,
                null_mut(),
                null_mut(),
                dacl,
                sacl,
                &mut all,
            )
        })?;
        Ok(Security { all, acl })
    }

    /// Whether some entry of `kind` satisfies `is`, given its header, its
    /// mask and its SID.
    fn has(&self, kind: u8, is: impl Fn(&ACE_HEADER, u32, PSID) -> bool) -> bool {
        if self.acl.is_null() {
            return false;
        }
        // Safety: the ACL is Windows' own, and both kinds asked for here
        // have a header, a mask and then the SID.
        unsafe {
            (0..u32::from((*self.acl).AceCount)).any(|i| {
                let mut ace: *mut c_void = null_mut();
                if GetAce(self.acl, i, &mut ace) == 0 {
                    return false;
                }
                let ace = ace as *const ACCESS_ALLOWED_ACE;
                (*ace).Header.AceType == kind
                    && is(
                        &(*ace).Header,
                        (*ace).Mask,
                        (&raw const (*ace).SidStart) as PSID,
                    )
            })
        }
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // Safety: allocated by the call that read or parsed it, freed once.
        unsafe { LocalFree(self.all as HLOCAL) };
    }
}

const _: () = assert!(size_of::<ACCESS_ALLOWED_ACE>() == size_of::<SYSTEM_MANDATORY_LABEL_ACE>());

fn grant(path: &Path, sid: &LocalSid, mask: u32, inherit: u32) -> Result<()> {
    let name = wide(path);
    let now = Security::read(&name, DACL_SECURITY_INFORMATION)?;
    let kept = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE | NO_PROPAGATE_INHERIT_ACE;
    let given = now.has(ALLOWED, |header, has, to| {
        // Safety: both SIDs are valid.
        has & mask == mask
            && u32::from(header.AceFlags) & kept == inherit
            && unsafe { EqualSid(to, sid.0) } != 0
    });
    if given {
        return Ok(());
    }
    if mask == READ && now.has(ALLOWED, reads_as_any_container(inherit)?) {
        return Ok(());
    }
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: inherit,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: sid.0.cast(),
        },
    };
    let mut acl = null_mut();
    // Safety: the entry and the ACL it adds to outlive the calls, and the
    // new ACL is freed once written.
    unsafe {
        check(SetEntriesInAclW(1, &entry, now.acl, &mut acl))?;
        let done = check(SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl,
            null(),
        ));
        LocalFree(acl as HLOCAL);
        done
    }
}

/// Whether an entry lets every container read, as Program Files' does,
/// whose permissions only an administrator changes.
fn reads_as_any_container(inherit: u32) -> Result<impl Fn(&ACE_HEADER, u32, PSID) -> bool> {
    let every = LocalSid::parse("S-1-15-2-1")?;
    Ok(move |header: &ACE_HEADER, has: u32, to: PSID| {
        let every = &every;
        has & READ == READ
            && u32::from(header.AceFlags) & inherit == inherit
            // Safety: both SIDs are valid.
            && unsafe { EqualSid(to, every.0) } != 0
    })
}

/// A SID `ConvertStringSidToSidW` allocated.
struct LocalSid(PSID);

impl LocalSid {
    fn parse(text: &str) -> Result<LocalSid> {
        let mut sid = null_mut();
        // Safety: the text ends in a NUL. The SID is freed in `drop`.
        if unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &mut sid) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(LocalSid(sid))
    }
}

impl Drop for LocalSid {
    fn drop(&mut self) {
        // Safety: freed once, as that call says to.
        unsafe { LocalFree(self.0 as HLOCAL) };
    }
}

/// `policy` is SDDL's: `NW` refuses writes from below `level`, `NR` reads.
fn label(path: &Path, level: u32, policy: &str, whole: bool) -> Result<()> {
    let name = wide(path);
    let flags = if whole { "OICI" } else { "" };
    let text = wide(format!("S:(ML;{flags};{policy};;;S-1-16-{level})"));
    let mut all = null_mut();
    let (mut present, mut acl, mut defaulted) = (0, null_mut(), 0);
    // Safety: the text ends in a NUL; the descriptor is freed by `want`.
    let want = unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut all,
            null_mut(),
        ) == 0
        {
            return Err(Error::last_os_error());
        }
        if GetSecurityDescriptorSacl(all, &mut present, &mut acl, &mut defaulted) == 0 {
            LocalFree(all as HLOCAL);
            return Err(Error::last_os_error());
        }
        Security { all, acl }
    };
    let kept = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
    let labelled =
        Security::read(&name, LABEL_SECURITY_INFORMATION)?.has(LABEL, |header, has, to| {
            want.has(LABEL, |wanted, mask, at| {
                // Safety: both SIDs are valid.
                has == mask
                    && u32::from(header.AceFlags) & kept == u32::from(wanted.AceFlags) & kept
                    && unsafe { EqualSid(to, at) } != 0
            })
        });
    if labelled {
        return Ok(());
    }
    // Safety: the ACL is `want`'s, which outlives the call.
    check(unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null(),
            want.acl,
        )
    })
}

fn check(code: u32) -> Result<()> {
    match code {
        0 => Ok(()),
        code => Err(Error::from_raw_os_error(code as i32)),
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store's journal comes and goes while the library is in use.
    #[test]
    fn a_file_gone_since_it_was_listed_stops_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("disk_stats.sqlite-journal");
        let key = LocalSid::parse(&key("a test")).unwrap();
        for give in [Give::Write, Give::Read, Give::Nothing] {
            put_all(vec![(gone.clone(), give)], Some(&key)).unwrap();
        }
    }
}
