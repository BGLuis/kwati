/// Gives the memory that this process freed back to the system. Call it after freeing a lot, and
/// not from the UI thread: it takes milliseconds, and locks each arena of the allocator in turn.
///
/// Only glibc needs it, because it keeps what each thread frees in the arena of that thread.
/// Elsewhere this does nothing.
pub fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}
