use std::ffi::{OsStr, OsString};
use std::io::{Error, ErrorKind, Result};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    SetHandleInformation, ERROR_ACCESS_DENIED, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, GetLengthSid, SetTokenInformation, TokenIntegrityLevel,
    SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, TOKEN_ALL_ACCESS, TOKEN_MANDATORY_LABEL,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, InitializeProcThreadAttributeList,
    OpenProcessToken, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// Just under medium (`S-1-16-8192`), where a person's programs run, and
/// above low, where Windows' own sign-in and TLS stores stop answering.
const JUST_UNDER_MEDIUM: &str = "S-1-16-7936";

/// `SE_GROUP_INTEGRITY` and `SE_GROUP_ENABLED`.
const INTEGRITY: u32 = 0x20;
const ENABLED: u32 = 0x4;

/// The AppContainer a program starts in, and the one capability it holds.
struct Container<'a> {
    name: &'a OsStr,
    capability: &'a OsStr,
}

pub fn run(args: &[OsString]) -> Result<i32> {
    let (container, command) = match args.split_first() {
        Some((kind, rest)) if kind == "level" => (None, rest),
        Some((kind, [name, capability, rest @ ..])) if kind == "container" => {
            (Some(Container { name, capability }), rest)
        }
        _ => return Err(usage()),
    };
    let (program, args) = command.split_first().ok_or_else(usage)?;
    let program = find(program)?;
    let line = command_line(&program, args)?;
    let (process, main_thread) = start(container, &program, line)?;
    let job = job()?;
    let held = |ok: i32| match ok {
        0 => Err(Error::last_os_error()),
        _ => Ok(()),
    };
    // Safety: handles of ours, open until this returns; the exit code is a
    // local.
    unsafe {
        let assigned = held(AssignProcessToJobObject(raw(&job), raw(&process)));
        if let Err(e) = assigned {
            TerminateProcess(raw(&process), 126);
            return Err(e);
        }
        if ResumeThread(raw(&main_thread)) == u32::MAX {
            return Err(Error::last_os_error());
        }
        if WaitForSingleObject(raw(&process), INFINITE) != WAIT_OBJECT_0 {
            return Err(Error::last_os_error());
        }
        let mut code = 0;
        held(GetExitCodeProcess(raw(&process), &mut code))?;
        Ok(code as i32)
    }
}

fn usage() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "usage: datalib-sandbox-exec (container <name> <capability> | level) <program> <argument>...",
    )
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle() as HANDLE
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// `program` as `std::process::Command` finds one: a path as it is, a bare
/// name in each folder of `PATH`, with `.exe` where it has no extension.
fn find(program: &OsStr) -> Result<PathBuf> {
    let path = Path::new(program);
    let named = if path.extension().is_none() {
        path.with_extension("exe")
    } else {
        path.to_path_buf()
    };
    let bare = path.components().count() == 1 && !path.is_absolute();
    let found = if bare {
        std::env::var_os("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join(&named))
            .find(|p| p.is_file())
    } else {
        [named, path.to_path_buf()]
            .into_iter()
            .find(|p| p.is_file())
    };
    let found = found.ok_or_else(|| {
        Error::new(
            ErrorKind::NotFound,
            format!("no program {}", path.display()),
        )
    })?;
    let script = found
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"));
    if script {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "{} is a batch file, which reads its arguments as commands; name the program it runs",
                found.display()
            ),
        ));
    }
    Ok(found)
}

/// One command line that a program's C runtime splits back into `args`.
fn command_line(program: &Path, args: &[OsString]) -> Result<Vec<u16>> {
    let mut line = Vec::new();
    quote(program.as_os_str(), &mut line);
    for arg in args {
        line.push(u16::from(b' '));
        quote(arg, &mut line);
    }
    if line.contains(&0) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "an argument holds a NUL",
        ));
    }
    line.push(0);
    Ok(line)
}

/// Quoted always. A backslash is itself except in a run that ends at a
/// quote, where each is doubled.
fn quote(arg: &OsStr, line: &mut Vec<u16>) {
    let (quote, slash) = (u16::from(b'"'), u16::from(b'\\'));
    line.push(quote);
    let mut slashes = 0;
    for unit in arg.encode_wide() {
        if unit == slash {
            slashes += 1;
        } else {
            if unit == quote {
                line.extend(std::iter::repeat_n(slash, slashes + 1));
            }
            slashes = 0;
        }
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(slash, slashes));
    line.push(quote);
}

/// The program, suspended, and its one thread.
fn start(
    container: Option<Container>,
    program: &Path,
    mut line: Vec<u16>,
) -> Result<(OwnedHandle, OwnedHandle)> {
    let (mut sid, mut capability) = (null_mut(), null_mut());
    if let Some(Container {
        name,
        capability: text,
    }) = &container
    {
        // Safety: both strings end in a NUL. The SIDs are kept until we exit.
        if unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &mut capability) } == 0 {
            return Err(Error::last_os_error());
        }
        let made =
            unsafe { DeriveAppContainerSidFromAppContainerName(wide(name).as_ptr(), &mut sid) };
        if made < 0 {
            return Err(Error::other(format!(
                "no container {}: HRESULT {made:#x}",
                name.display()
            )));
        }
    }
    let mut capability = SID_AND_ATTRIBUTES {
        Sid: capability,
        Attributes: ENABLED,
    };
    let contained = SECURITY_CAPABILITIES {
        AppContainerSid: sid,
        Capabilities: &mut capability,
        CapabilityCount: 1,
        Reserved: 0,
    };
    // Safety: every pointer handed over is to a local that outlives the
    // call it is for, the attribute list's two values included, and each
    // handle returned is owned once.
    unsafe {
        let std = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|h| GetStdHandle(h));
        let mut passed: Vec<HANDLE> = std
            .into_iter()
            .filter(|h| !h.is_null() && *h != INVALID_HANDLE_VALUE)
            .collect();
        for handle in &passed {
            SetHandleInformation(*handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        }
        // Windows refuses a list that names one handle twice.
        passed.sort();
        passed.dedup();

        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let attributes = buffer.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        let ok = |code: i32| match code {
            0 => Err(Error::last_os_error()),
            _ => Ok(()),
        };
        ok(InitializeProcThreadAttributeList(
            attributes, 2, 0, &mut size,
        ))?;
        if !passed.is_empty() {
            ok(UpdateProcThreadAttribute(
                attributes,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                passed.as_ptr().cast(),
                size_of_val(passed.as_slice()),
                null_mut(),
                null(),
            ))?;
        }
        if container.is_some() {
            ok(UpdateProcThreadAttribute(
                attributes,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&raw const contained).cast(),
                size_of_val(&contained),
                null_mut(),
                null(),
            ))?;
        }
        let mut startup: STARTUPINFOEXW = std::mem::zeroed();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        [
            startup.StartupInfo.hStdInput,
            startup.StartupInfo.hStdOutput,
            startup.StartupInfo.hStdError,
        ] = std;
        startup.lpAttributeList = attributes;

        let token = token(container.is_none())?;
        let mut started: PROCESS_INFORMATION = std::mem::zeroed();
        let made = CreateProcessAsUserW(
            raw(&token),
            wide(program.as_os_str()).as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            i32::from(!passed.is_empty()),
            CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
            null(),
            null(),
            &startup.StartupInfo,
            &mut started,
        );
        if made == 0 {
            return Err(not_started(
                program,
                container.is_some(),
                Error::last_os_error(),
            ));
        }
        Ok((
            OwnedHandle::from_raw_handle(started.hProcess),
            OwnedHandle::from_raw_handle(started.hThread),
        ))
    }
}

fn not_started(program: &Path, contained: bool, e: Error) -> Error {
    let why = if contained && e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
        ". With `network = \"none\"` a program may read only its library, Datalib's own \
         folders, Windows and Program Files (docs/dev/windows.md)"
    } else {
        ""
    };
    Error::new(e.kind(), format!("start {}: {e}{why}", program.display()))
}

/// A copy of this process's token, at [`JUST_UNDER_MEDIUM`] if `lowered`.
fn token(lowered: bool) -> Result<OwnedHandle> {
    let (mut own, mut copy) = (null_mut(), null_mut());
    // Safety: each handle returned is owned once; the SID and the label
    // naming it outlive the call that reads them.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) == 0 {
            return Err(Error::last_os_error());
        }
        let own = OwnedHandle::from_raw_handle(own);
        if CreateRestrictedToken(raw(&own), 0, 0, null(), 0, null(), 0, null(), &mut copy) == 0 {
            return Err(Error::last_os_error());
        }
        let copy = OwnedHandle::from_raw_handle(copy);
        if lowered {
            let mut sid = null_mut();
            if ConvertStringSidToSidW(wide(OsStr::new(JUST_UNDER_MEDIUM)).as_ptr(), &mut sid) == 0 {
                return Err(Error::last_os_error());
            }
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid,
                    Attributes: INTEGRITY,
                },
            };
            if SetTokenInformation(
                raw(&copy),
                TokenIntegrityLevel,
                (&raw const label).cast(),
                size_of_val(&label) as u32 + GetLengthSid(sid),
            ) == 0
            {
                return Err(Error::last_os_error());
            }
        }
        Ok(copy)
    }
}

fn job() -> Result<OwnedHandle> {
    // Safety: the limits are a local, and the handle is owned once.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ) == 0
        {
            return Err(Error::last_os_error());
        }
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStringExt as _;

    use super::*;

    /// What a program's C runtime would split wrongly: a space, a quote, a
    /// folder's closing backslash, nothing at all.
    #[test]
    fn an_argument_reaches_the_program_as_it_was() {
        let args = ["plain", "two words", r#"a "b" \"#, r"C:\a dir\", ""].map(OsString::from);
        let line = command_line(Path::new(r"C:\x y\p.exe"), &args).unwrap();
        let line = OsString::from_wide(&line[..line.len() - 1]);
        assert_eq!(
            line,
            r#""C:\x y\p.exe" "plain" "two words" "a \"b\" \\" "C:\a dir\\" """#
        );
    }
}
