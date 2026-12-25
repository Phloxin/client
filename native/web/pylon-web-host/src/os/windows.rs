use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::File,
    io, mem,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    },
    path::Path,
    ptr,
    time::{Duration, Instant},
};

use pylon_web_ipc::{Receiver, Sender, pair};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{JobObjects::*, Threading::*},
};

use crate::host::HostConfig;

/// The helper, and the job it and all it starts are in. The system ends a job's processes with the
/// last handle to it, and only this process has one.
pub struct Process {
    process: OwnedHandle,
    id: u32,
    job: OwnedHandle,
}

/// 0 is a failure, as most calls have it.
fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn owned(handle: RawHandle) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: called with what a call has just made, which nobody else has.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// A job that ends what is in it when its last handle is closed, which the system does for a client
/// however that ends.
fn job() -> io::Result<OwnedHandle> {
    // SAFETY: no name and no attributes; the limits are a valid structure of the size given.
    unsafe {
        let job = owned(CreateJobObjectW(ptr::null(), ptr::null()))?;
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        Ok(job)
    }
}

/// What a new process is given beside its command line.
struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only says how much room there has to be, and fails in doing so.
        // The second gets that much, aligned as the pointers in it are.
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &mut size);
            let mut list = Self(vec![0; size.div_ceil(size_of::<usize>())]);
            check(InitializeProcThreadAttributeList(
                list.get(),
                count,
                0,
                &mut size,
            ))?;
            Ok(list)
        }
    }

    fn get(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    /// `values` have to stay where they are until the process has been made.
    fn set(&mut self, attribute: u32, values: &[RawHandle]) -> io::Result<()> {
        // SAFETY: the list was initialised, and the values are valid for their size.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.get(),
                0,
                attribute as usize,
                values.as_ptr().cast(),
                size_of_val(values),
                ptr::null_mut(),
                ptr::null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: only ever made initialised.
        unsafe { DeleteProcThreadAttributeList(self.get()) };
    }
}

/// Starts the helper inside its job, so that there is no moment at which it is not in it.
pub fn start(config: &HostConfig, arguments: &[String]) -> io::Result<(Process, Sender, Receiver)> {
    let (ours, theirs) = pair()?;
    let log = match &config.log {
        Some(path) => Some(File::options().create(true).append(true).open(path)?),
        None => None,
    };
    let mut inherited: Vec<RawHandle> = theirs.handles().to_vec();
    inherited.extend(log.as_ref().map(File::as_raw_handle));
    for handle in &inherited {
        // SAFETY: open handles of this process. They are closed again below.
        check(unsafe { SetHandleInformation(*handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    let job = job()?;
    let jobs = [job.as_raw_handle()];
    let mut attributes = Attributes::new(2)?;
    // Only these, whatever else in this process can be inherited.
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;

    let program = wide(config.helper.as_os_str());
    let channel = format!("--pylon-channel={}", theirs.argument());
    let mut line = OsString::new();
    let words = [config.helper.as_os_str(), channel.as_ref()];
    for word in words.into_iter().chain(arguments.iter().map(OsStr::new)) {
        append(&mut line, word);
    }
    let mut line = wide(&line);
    let environment = (!config.env.is_empty()).then(|| environment(&config.env));
    let folder = config
        .helper
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let folder = folder.map(|folder| wide(folder.as_os_str()));

    // SAFETY: every pointer is to something that lives until the call returns; the texts end with a
    // zero, and the block of the environment with two. The two handles made are ours.
    unsafe {
        let mut startup: STARTUPINFOEXW = mem::zeroed();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attributes.get();
        if let Some(log) = &log {
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdOutput = log.as_raw_handle();
            startup.StartupInfo.hStdError = log.as_raw_handle();
        }
        let mut made: PROCESS_INFORMATION = mem::zeroed();
        check(CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            environment
                .as_ref()
                .map_or(ptr::null(), |block| block.as_ptr().cast()),
            folder
                .as_ref()
                .map_or(ptr::null(), |folder| folder.as_ptr()),
            ptr::from_ref(&startup.StartupInfo),
            &mut made,
        ))?;
        let process = owned(made.hProcess)?;
        drop(owned(made.hThread)?);
        // The helper's ends are the helper's alone from here on, or its end would not be seen.
        drop(theirs);
        let (sender, receiver) = ours.connect(process.try_clone()?);
        let id = made.dwProcessId;
        Ok((Process { process, id, job }, sender, receiver))
    }
}

/// With a zero at its end.
fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Adds a word to a command line so that it is read back as it is: in quotes, with the quotes in it
/// and the backslashes before any quote escaped.
fn append(line: &mut OsString, word: &OsStr) {
    use std::os::windows::ffi::OsStringExt;
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let mut quoted = Vec::new();
    if !line.is_empty() {
        quoted.push(b' ' as u16);
    }
    quoted.push(QUOTE);
    let mut backslashes = 0;
    for unit in word.encode_wide() {
        if unit == QUOTE {
            quoted.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
        }
        backslashes = if unit == BACKSLASH {
            backslashes + 1
        } else {
            0
        };
        quoted.push(unit);
    }
    quoted.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    quoted.push(QUOTE);
    line.push(OsString::from_wide(&quoted));
}

/// This process's environment with `more`, as a new process takes it: sorted, its names the same in
/// any case.
fn environment(more: &[(OsString, OsString)]) -> Vec<u16> {
    let mut all = BTreeMap::new();
    for (name, value) in std::env::vars_os().chain(more.iter().cloned()) {
        all.insert(name.to_ascii_uppercase(), (name, value));
    }
    let mut block = Vec::new();
    for (name, value) in all.values() {
        block.extend(name.encode_wide().chain([b'=' as u16]));
        block.extend(value.encode_wide().chain([0]));
    }
    block.push(0);
    block
}

fn milliseconds(time: Duration) -> u32 {
    // Never the largest, which means for ever.
    time.as_millis().min(u32::MAX as u128 - 1) as u32
}

impl Process {
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn wait(&mut self, most: Duration) -> Option<i32> {
        let process = self.process.as_raw_handle();
        let mut code = 0;
        // SAFETY: the handle is open, and `code` a valid place.
        unsafe {
            if WaitForSingleObject(process, milliseconds(most)) != WAIT_OBJECT_0 {
                return None;
            }
            check(GetExitCodeProcess(process, &mut code)).ok()?;
        }
        Some(code as i32)
    }

    /// Ends what is left of it and of all it started.
    pub fn kill(&mut self) {
        // SAFETY: the job is open.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
    }

    /// Waits until the system has cleared them all away. They go one after the other, and hold
    /// files until they have. False if that takes longer.
    pub fn cleared(&self, most: Duration) -> bool {
        let until = Instant::now() + most;
        while self.running() > 0 {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// How many processes the job has.
    fn running(&self) -> u32 {
        // SAFETY: a structure of the size given, which any values are valid for.
        unsafe {
            let mut now: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = mem::zeroed();
            let asked = QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                ptr::from_mut(&mut now).cast(),
                size_of_val(&now) as u32,
                ptr::null_mut(),
            );
            if asked == 0 { 0 } else { now.ActiveProcesses }
        }
    }
}

/// The user's own folder for passing files is no other user's to read, and so is what is in it.
pub fn make_private_folder(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

pub fn is_running(pid: u32) -> bool {
    // SAFETY: a plain call; what it gives is closed by its owner.
    let process = owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) });
    match process {
        // SAFETY: the handle is open.
        Ok(process) => unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT },
        // It is there, and somebody else's.
        Err(error) => error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_keeps_its_words() {
        let mut line = OsString::new();
        for word in [r"C:\a b\x.exe", r"--p=C:\t\", r#"a"b"#, r#"\""#] {
            append(&mut line, OsStr::new(word));
        }
        let expected = r#""C:\a b\x.exe" "--p=C:\t\\" "a\"b" "\\\"""#;
        assert_eq!(line, expected);
    }

    #[test]
    fn a_name_in_another_case_is_the_same_name() {
        let block = environment(&[("pAtH".into(), "x".into()), ("NEW".into(), "y".into())]);
        let text = String::from_utf16(&block).unwrap();
        assert!(text.ends_with("\0\0"));
        let paths = text
            .split('\0')
            .filter(|e| e.to_ascii_uppercase().starts_with("PATH="));
        assert_eq!(paths.collect::<Vec<_>>(), ["pAtH=x"]);
        assert!(text.split('\0').any(|entry| entry == "NEW=y"));
    }

    #[test]
    fn this_process_runs_and_none_has_the_last_number() {
        assert!(is_running(std::process::id()));
        assert!(!is_running(u32::MAX - 1));
    }
}
