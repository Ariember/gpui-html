//! Blitz 0.2 prints recoverable HTML errors to stdout, including for documents
//! without a doctype. Reserve the inherited pipe for framed replies before any
//! parser runs. Discard unstructured third-party output, which can contain page
//! data. Structured errors still travel over the private reply channel.
use std::{fs::File, io};

#[cfg(windows)]
pub fn take_reply_channel() -> io::Result<File> {
    use std::os::windows::io::{AsHandle, AsRawHandle, IntoRawHandle, RawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetStdHandle(id: u32, handle: RawHandle) -> i32;
    }
    const STD_OUTPUT_HANDLE: u32 = -11_i32 as u32;
    let reply = io::stdout().as_handle().try_clone_to_owned()?;
    let sink = File::create("NUL")?;
    // SAFETY: this is called once before threads or parser initialization. The
    // sink is live and becomes the process standard handle until process exit.
    if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, sink.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _ = sink.into_raw_handle();
    Ok(reply.into())
}

#[cfg(unix)]
pub fn take_reply_channel() -> io::Result<File> {
    use std::os::fd::{AsFd, AsRawFd, RawFd};
    unsafe extern "C" {
        fn dup2(from: RawFd, to: RawFd) -> i32;
    }
    let stdout = io::stdout();
    let reply = stdout.as_fd().try_clone_to_owned()?;
    let sink = File::create("/dev/null")?;
    // SAFETY: both descriptors are open and the process is single-threaded.
    // dup2 installs its own reference to the sink in the stdout slot.
    if unsafe { dup2(sink.as_raw_fd(), stdout.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(reply.into())
}
