//! Garde l'écran allumé et l'ordinateur éveillé pendant la lecture : un set au contrôleur ne touche ni
//! souris ni clavier, et le système croit l'ordinateur inutilisé.
//!
//! Demande temporaire, sans changer aucun réglage. Elle disparaît avec le programme, même s'il plante.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Une pause entre deux morceaux ne doit pas éteindre l'écran.
const LINGER: Duration = Duration::from_secs(180);

pub struct Awake {
    tx: Sender<bool>,
    errors: Receiver<String>,
    on: bool,
    last_active: Option<Instant>,
}

impl Awake {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        let (failed, errors) = channel();
        // Un seul thread du début à la fin : Windows lie la demande à celui qui la fait. Et D-Bus peut
        // être lent.
        let spawned = std::thread::Builder::new().name("dj-eveil".into()).spawn(move || {
            let mut hold = None;
            while let Ok(on) = rx.recv() {
                drop(hold.take());
                if on {
                    match system::Hold::new() {
                        Ok(h) => hold = Some(h),
                        Err(e) => drop(failed.send(format!("L'écran peut s'éteindre : {e}"))),
                    }
                }
            }
        });
        // Sans thread, `tx` n'a plus de destinataire et les demandes sont ignorées.
        drop(spawned);
        Self { tx, errors, on: false, last_active: None }
    }

    /// À appeler régulièrement. Renvoie l'erreur à noter, s'il y en a une.
    pub fn update(&mut self, active: bool) -> Option<String> {
        if let Some(on) = self.change(active, Instant::now()) {
            let _ = self.tx.send(on);
        }
        self.errors.try_recv().ok()
    }

    /// Nouvelle demande à faire au système, si elle change.
    fn change(&mut self, active: bool, now: Instant) -> Option<bool> {
        if active {
            self.last_active = Some(now);
        }
        let on = self.last_active.is_some_and(|t| now.duration_since(t) < LINGER);
        (on != std::mem::replace(&mut self.on, on)).then_some(on)
    }
}

#[cfg(windows)]
mod system {
    use windows::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    pub struct Hold;

    impl Hold {
        pub fn new() -> Result<Self, String> {
            // SAFETY : simple appel système, sans pointeur.
            let before = unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
            };
            if before.0 == 0 { Err("refusé par Windows".into()) } else { Ok(Self) }
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            // SAFETY : idem.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::process::{Child, Command};

    /// `caffeinate` est livré avec macOS. `-w` : il s'arrête avec nous, même après un plantage.
    pub struct Hold(Child);

    impl Hold {
        pub fn new() -> Result<Self, String> {
            let pid = std::process::id().to_string();
            let c = Command::new("/usr/bin/caffeinate").args(["-d", "-i", "-w", &pid]).spawn();
            c.map(Self).map_err(|e| e.to_string())
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    use zbus::blocking::Connection;

    const NAME: &str = "org.freedesktop.ScreenSaver";
    const PATH: &str = "/org/freedesktop/ScreenSaver";

    /// Interface commune à GNOME, KDE et la plupart des bureaux. La demande tombe avec la connexion.
    pub struct Hold(Connection, u32);

    impl Hold {
        pub fn new() -> Result<Self, String> {
            let ask = || -> zbus::Result<Self> {
                let c = Connection::session()?;
                let args = ("Rust-DJ", "Lecture en cours");
                let cookie =
                    c.call_method(Some(NAME), PATH, Some(NAME), "Inhibit", &args)?.body().deserialize()?;
                Ok(Self(c, cookie))
            };
            ask().map_err(|e| e.to_string())
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            let _ = self.0.call_method(Some(NAME), PATH, Some(NAME), "UnInhibit", &self.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lingers_after_playback_then_lets_go() {
        let (mut a, t) = (Awake::new(), Instant::now());
        assert_eq!(a.change(false, t), None, "au repos : rien");
        assert_eq!(a.change(true, t), Some(true));
        assert_eq!(a.change(true, t + LINGER * 5), None, "déjà demandé");
        let end = t + LINGER * 5;
        assert_eq!(a.change(false, end + LINGER / 2), None, "courte pause");
        assert_eq!(a.change(false, end + LINGER), Some(false));
        assert_eq!(a.change(true, end + LINGER * 2), Some(true));
    }

    /// Ce que Windows applique vraiment, relu dans le système.
    #[cfg(windows)]
    #[test]
    fn windows_takes_the_request_into_account() {
        use windows::Win32::System::Power::{
            CallNtPowerInformation, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SystemExecutionState,
        };
        let mut a = Awake::new();
        assert_eq!(a.update(true), None);
        let wanted = (ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED).0;
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let mut state = 0u32;
            // SAFETY : la taille annoncée est celle de `state`.
            let r = unsafe {
                CallNtPowerInformation(SystemExecutionState, None, 0, Some((&raw mut state).cast()), 4)
            };
            if r.is_ok() && state & wanted == wanted {
                return;
            }
            assert!(Instant::now() < end, "état {state:#x}, {r:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
