//! Keeps macOS from slowing the Host down (App Nap) while it works for someone: the index being built, a device
//! following it. Napped in the background, the first index of a few thousand Sessions took 225–244 s instead of 112 s
//! (its thread waited on throttled disk writes); `LSAppNapIsDisabled` in the app's Info.plist did not change that. So
//! the app asks while it needs to and may nap the rest of the time. A process without windows (the daemon) is not
//! napped; the request costs nothing there.

/// App Nap stays off while one is alive.
pub struct Awake {
    #[cfg(target_os = "macos")]
    _activity: mac::Activity,
}

impl Awake {
    pub fn new(reason: &str) -> Self {
        #[cfg(not(target_os = "macos"))]
        let _ = reason;
        Awake {
            #[cfg(target_os = "macos")]
            _activity: mac::Activity::begin(reason),
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

    pub struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    // SAFETY: an opaque token, only handed back to `endActivity`, which any thread may call.
    unsafe impl Send for Activity {}

    impl Activity {
        pub fn begin(reason: &str) -> Self {
            autoreleasepool(|_| {
                Activity(
                    NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                        // Not napped, but the Mac may still sleep when idle.
                        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                        &NSString::from_str(reason),
                    ),
                )
            })
        }
    }

    impl Drop for Activity {
        fn drop(&mut self) {
            // SAFETY: the token `beginActivityWithOptions:reason:` returned.
            autoreleasepool(|_| unsafe { NSProcessInfo::processInfo().endActivity(&self.0) });
        }
    }
}
