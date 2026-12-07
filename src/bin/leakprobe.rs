//! Dev tool: repeats one background operation many times and prints memory,
//! to find which one leaks. Usage: leakprobe <media|media-reuse|uia|battery> <iterations>
use windows::core::{BSTR, VARIANT};
use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as Manager;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId,
};

fn mem(label: &str, i: usize) {
    let (ws, private) = taskdeck::diag::memory_mb();
    println!("{label} {i:5}: working={ws:6.1}MB private={private:6.1}MB");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("media");
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(600);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let every = (n / 6).max(1);
    match mode {
        // What media.rs does every second: a fresh manager, sessions, playback info, properties.
        "media" => {
            for i in 0..=n {
                if let Ok(m) = Manager::RequestAsync().and_then(|o| o.get()) {
                    if let Ok(list) = m.GetSessions() {
                        for j in 0..list.Size().unwrap_or(0) {
                            if let Ok(s) = list.GetAt(j) {
                                let _ = s.SourceAppUserModelId();
                                let _ = s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus());
                                let _ = s.TryGetMediaPropertiesAsync().and_then(|o| o.get());
                            }
                        }
                    }
                    let _ = m.GetCurrentSession();
                }
                if i % every == 0 {
                    mem("media", i);
                }
            }
        }
        // Same reads, but one manager for the whole run.
        "media-reuse" => {
            let m = Manager::RequestAsync().and_then(|o| o.get()).unwrap();
            for i in 0..=n {
                if let Ok(list) = m.GetSessions() {
                    for j in 0..list.Size().unwrap_or(0) {
                        if let Ok(s) = list.GetAt(j) {
                            let _ = s.SourceAppUserModelId();
                            let _ = s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus());
                            let _ = s.TryGetMediaPropertiesAsync().and_then(|o| o.get());
                        }
                    }
                }
                if i % every == 0 {
                    mem("reuse", i);
                }
            }
        }
        // What widget.rs's anchor thread does every 0.4-0.8 s.
        "uia" => unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let tray = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(BSTR::from("SystemTrayIcon"))).unwrap();
            let apps = uia
                .CreatePropertyCondition(UIA_ClassNamePropertyId, &VARIANT::from(BSTR::from("Taskbar.TaskListButtonAutomationPeer")))
                .unwrap();
            for i in 0..=n {
                for bar in taskdeck::widget::find_taskbars() {
                    if let Ok(root) = uia.ElementFromHandle(bar) {
                        for cond in [&tray, &apps] {
                            if let Ok(all) = root.FindAll(TreeScope_Descendants, cond) {
                                for k in 0..all.Length().unwrap_or(0) {
                                    let _ = all.GetElement(k).and_then(|e| e.CurrentBoundingRectangle());
                                }
                            }
                        }
                    }
                }
                if i % every == 0 {
                    mem("uia", i);
                }
            }
        },
        // Bluetooth battery scan done every 60 s (SetupDi).
        "battery" => {
            for i in 0..=n {
                let _ = taskdeck::battery::read();
                if i % every == 0 {
                    mem("battery", i);
                }
            }
        }
        // Which way of reading the play state stays current with one long-lived manager?
        // Plays the first session at ~2 s and pauses it at ~6 s (ends as it started: paused).
        "stale" => {
            use windows::Foundation::TypedEventHandler;
            use windows::Media::Control::{
                GlobalSystemMediaTransportControlsSession as Session,
                GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status, PlaybackInfoChangedEventArgs,
            };
            let status = |s: &Session| {
                s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).map(|st| if st == Status::Playing { "PLAY " } else { "pause" }).unwrap_or("?    ")
            };
            let fresh = || Manager::RequestAsync().and_then(|o| o.get()).ok().and_then(|m| m.GetSessions().ok()?.GetAt(0).ok());
            let m = Manager::RequestAsync().and_then(|o| o.get()).unwrap();
            let kept = m.GetSessions().unwrap().GetAt(0).unwrap();
            let events = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let ev = events.clone();
            let _token = kept.PlaybackInfoChanged(&TypedEventHandler::<Session, PlaybackInfoChangedEventArgs>::new(move |_, _| {
                ev.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }));
            for i in 0..20 {
                if i == 4 {
                    let _ = fresh().map(|s| s.TryPlayAsync().and_then(|o| o.get()));
                    println!("  -> play sent");
                }
                if i == 12 {
                    let _ = fresh().map(|s| s.TryPauseAsync().and_then(|o| o.get()));
                    println!("  -> pause sent");
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                let listed = m.GetSessions().ok().and_then(|l| l.GetAt(0).ok());
                println!(
                    "{:4.1}s kept+event={} kept-list={} new-manager={} events={}",
                    (i + 1) as f32 * 0.5,
                    status(&kept),
                    listed.as_ref().map(|s| status(s)).unwrap_or("?    "),
                    fresh().as_ref().map(|s| status(s)).unwrap_or("?    "),
                    events.load(std::sync::atomic::Ordering::Relaxed)
                );
            }
        }
        // Drawing the widget image (fonts, GDI surface) many times.
        "compose" => {
            let v = taskdeck::render::View {
                mic: Some(false),
                speaker: Some(false),
                battery: Some(87),
                media: Some(taskdeck::demo::media(true)),
                media_text_w: 120,
                ..Default::default()
            };
            for i in 0..=n {
                let l = taskdeck::render::layout(&v, 1.0, 48);
                let _ = taskdeck::render::compose(&v, &l, 1.0);
                if i % every == 0 {
                    mem("compose", i);
                }
            }
        }
        // Audio capture switched on and off repeatedly, then left running.
        "spectrum" => {
            let exe = args.get(3).cloned().unwrap_or_else(|| "spotify.exe".into());
            taskdeck::spectrum::set_target(Some(&exe));
            taskdeck::spectrum::start();
            for i in 0..=n {
                taskdeck::spectrum::set_active(i % 2 == 0);
                std::thread::sleep(std::time::Duration::from_millis(400));
                if i % every == 0 {
                    mem("spectrum", i);
                    println!("   {:?}", taskdeck::spectrum::status());
                }
            }
        }
        _ => println!("unknown mode"),
    }
}
