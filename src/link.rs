//! Ableton Link: tempo, beat phase and start/stop shared with Live, Resolume and other apps
//! on the local network. A thin safe wrapper over the vendored `abl_link` C API.

use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct AblLink {
    impl_: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AblSessionState {
    impl_: *mut c_void,
}

unsafe extern "C" {
    fn abl_link_create(bpm: f64) -> AblLink;
    fn abl_link_destroy(link: AblLink);
    fn abl_link_enable(link: AblLink, enable: bool);
    fn abl_link_enable_start_stop_sync(link: AblLink, enabled: bool);
    fn abl_link_num_peers(link: AblLink) -> u64;
    fn abl_link_clock_micros(link: AblLink) -> i64;
    fn abl_link_create_session_state() -> AblSessionState;
    fn abl_link_destroy_session_state(state: AblSessionState);
    #[cfg_attr(not(test), allow(dead_code))] // the app-thread API: used to simulate peers in tests
    fn abl_link_capture_app_session_state(link: AblLink, state: AblSessionState);
    fn abl_link_capture_audio_session_state(link: AblLink, state: AblSessionState);
    fn abl_link_commit_audio_session_state(link: AblLink, state: AblSessionState);
    #[cfg_attr(not(test), allow(dead_code))] // the app-thread API: used to simulate peers in tests
    fn abl_link_commit_app_session_state(link: AblLink, state: AblSessionState);
    fn abl_link_tempo(state: AblSessionState) -> f64;
    fn abl_link_set_tempo(state: AblSessionState, bpm: f64, at_time: i64);
    fn abl_link_beat_at_time(state: AblSessionState, time: i64, quantum: f64) -> f64;
    fn abl_link_request_beat_at_time(state: AblSessionState, beat: f64, time: i64, quantum: f64);
    fn abl_link_set_is_playing(state: AblSessionState, is_playing: bool, time: u64);
    fn abl_link_is_playing(state: AblSessionState) -> bool;
    fn abl_link_request_beat_at_start_playing_time(state: AblSessionState, beat: f64, quantum: f64);
}

/// A Link session member. Enabled on creation; dropping it leaves the session.
pub struct Link {
    link: AblLink,
    state: AblSessionState,
}

// abl_link is thread-safe for the "app" session-state functions used here; the wrapper is
// only ever driven from one thread at a time anyway.
unsafe impl Send for Link {}

/// The shared session as seen at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snapshot {
    pub tempo: f64,
    pub beat: f64,
    pub playing: bool,
    pub peers: u64,
}

impl Link {
    pub fn new(bpm: f64) -> Self {
        unsafe {
            let link = abl_link_create(bpm);
            abl_link_enable_start_stop_sync(link, true);
            abl_link_enable(link, true);
            Self { link, state: abl_link_create_session_state() }
        }
    }

    /// Microseconds on Link's clock.
    pub fn now(&self) -> i64 {
        unsafe { abl_link_clock_micros(self.link) }
    }

    /// The session at `at` (Link micros); `quantum` is beats per bar.
    #[cfg_attr(not(test), allow(dead_code))] // the app-thread API: used to simulate peers in tests
    pub fn snapshot(&mut self, at: i64, quantum: f64) -> Snapshot {
        unsafe {
            abl_link_capture_app_session_state(self.link, self.state);
            Snapshot {
                tempo: abl_link_tempo(self.state),
                beat: abl_link_beat_at_time(self.state, at, quantum),
                playing: abl_link_is_playing(self.state),
                peers: abl_link_num_peers(self.link),
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))] // the app-thread API: used to simulate peers in tests
    pub fn set_tempo(&mut self, bpm: f64) {
        unsafe {
            abl_link_capture_app_session_state(self.link, self.state);
            abl_link_set_tempo(self.state, bpm, self.now());
            abl_link_commit_app_session_state(self.link, self.state);
        }
    }

    /// Starts or stops everyone with start/stop sync on. Starting puts beat 0 at the start.
    #[cfg_attr(not(test), allow(dead_code))] // the app-thread API: used to simulate peers in tests
    pub fn set_playing(&mut self, playing: bool, quantum: f64) {
        unsafe {
            abl_link_capture_app_session_state(self.link, self.state);
            abl_link_set_is_playing(self.state, playing, self.now() as u64);
            if playing {
                abl_link_request_beat_at_start_playing_time(self.state, 0.0, quantum);
            }
            abl_link_commit_app_session_state(self.link, self.state);
        }
    }

    /// Asks for beat 0 now. Alone in a session this jumps; with peers, Link keeps the shared
    /// phase and only the bar count changes.
    #[cfg_attr(not(test), allow(dead_code))] // the app-thread API: used to simulate peers in tests
    pub fn restart(&mut self, quantum: f64) {
        unsafe {
            abl_link_capture_app_session_state(self.link, self.state);
            abl_link_request_beat_at_time(self.state, 0.0, self.now(), quantum);
            abl_link_commit_app_session_state(self.link, self.state);
        }
    }
}

/// Calls made from the audio thread: Link's audio-thread session functions are realtime-safe
/// (no locks, no allocation).
impl Link {
    /// The session at `at` (Link micros) with any pending edits applied, as seen from the
    /// audio thread.
    pub fn audio_update(&mut self, at: i64, quantum: f64, edits: AudioEdits) -> Snapshot {
        unsafe {
            abl_link_capture_audio_session_state(self.link, self.state);
            let mut commit = false;
            if let Some(bpm) = edits.tempo {
                abl_link_set_tempo(self.state, bpm, at);
                commit = true;
            }
            if let Some(playing) = edits.playing {
                abl_link_set_is_playing(self.state, playing, at as u64);
                if playing {
                    abl_link_request_beat_at_start_playing_time(self.state, 0.0, quantum);
                }
                commit = true;
            }
            if edits.restart {
                abl_link_request_beat_at_time(self.state, 0.0, at, quantum);
                commit = true;
            }
            if commit {
                abl_link_commit_audio_session_state(self.link, self.state);
            }
            Snapshot {
                tempo: abl_link_tempo(self.state),
                beat: abl_link_beat_at_time(self.state, at, quantum),
                playing: abl_link_is_playing(self.state),
                peers: abl_link_num_peers(self.link),
            }
        }
    }
}

/// User changes to push into the session on the next audio block.
#[derive(Clone, Copy, Default, Debug)]
pub struct AudioEdits {
    pub tempo: Option<f64>,
    pub playing: Option<bool>,
    pub restart: bool,
}

impl Drop for Link {
    fn drop(&mut self) {
        unsafe {
            abl_link_enable(self.link, false);
            abl_link_destroy_session_state(self.state);
            abl_link_destroy(self.link);
        }
    }
}

/// Link instances in one process all join the same session, so tests that create them must
/// not overlap.
#[cfg(test)]
pub static TEST_SESSION: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Two Link instances in one process find each other over loopback and share tempo.
    #[test]
    fn two_peers_share_tempo() {
        let _session = TEST_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        let mut a = Link::new(120.0);
        let mut b = Link::new(90.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while a.snapshot(a.now(), 4.0).peers == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let peers = a.snapshot(a.now(), 4.0).peers;
        if peers == 0 {
            // No multicast on this network (firewall/VPN); nothing more to check.
            eprintln!("link peers never met; skipping tempo check");
            return;
        }
        a.set_tempo(133.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while (b.snapshot(b.now(), 4.0).tempo - 133.0).abs() > 0.01 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (sa, sb) = (a.snapshot(a.now(), 4.0), b.snapshot(b.now(), 4.0));
        assert!((sb.tempo - 133.0).abs() < 0.01, "a {sa:?} b {sb:?}");
    }

    #[test]
    fn alone_the_beat_advances_with_tempo() {
        let _session = TEST_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        let mut l = Link::new(120.0);
        let t = l.now();
        let a = l.snapshot(t, 4.0).beat;
        let b = l.snapshot(t + 500_000, 4.0).beat;
        assert!((b - a - 1.0).abs() < 1e-6, "half a second at 120 BPM is one beat: {}", b - a);
    }
}
