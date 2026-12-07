fn main() {
    // `MallocLargeCache=0` comes from Info.plist (`LSEnvironment`): macOS malloc otherwise keeps the large blocks the
    // Host frees (parsing big Sessions, the first index) and counts them as the app's memory, about 800 MB against
    // some 60 MB in use. malloc reads it before `main`; the tools the app runs (ccrpc, and claude through it) do not
    // inherit it.
    // SAFETY: no other thread yet.
    unsafe { std::env::remove_var("MallocLargeCache") };
    codeck_lib::run()
}
