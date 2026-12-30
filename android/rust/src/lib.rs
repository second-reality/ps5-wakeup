//! Native library of the Android application: gives [`ps5_wakeup::session`]
//! to the class `Native`, written in Kotlin.
//!
//! The state to show is given as JSON by `nextState`, which waits for a
//! change: nothing here calls Kotlin.

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JObject, JString};
use jni::sys::jboolean;
use jni::{Env, EnvUnowned, jni_mangle};
use ps5_wakeup::config;
use ps5_wakeup::session::{Session, Status, WakeState};
use ps5_wakeup::spotify::ENABLE_WAKE_HELP;
use ps5_wakeup::wake::WakeError;
use serde_json::{Value, json};

/// Whether there is something new to show.
#[derive(Default)]
struct Changed {
    changed: Mutex<bool>,
    condition: Condvar,
}

impl Changed {
    fn set(&self) {
        *lock(&self.changed) = true;
        self.condition.notify_all();
    }

    /// Wait for a change since the last call.
    fn wait(&self) {
        let mut changed = lock(&self.changed);
        while !*changed {
            changed = self
                .condition
                .wait(changed)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *changed = false;
    }
}

struct App {
    session: Mutex<Session>,
    changed: Arc<Changed>,
}

impl App {
    fn new(folder: &str) -> Self {
        let changed = Arc::new(Changed::default());
        let notified = changed.clone();
        let config = Path::new(folder).join(config::FILE);
        Self {
            session: Mutex::new(Session::new(Some(config), move || notified.set())),
            changed,
        }
    }
}

/// Lives as long as the process: Android may close the window and open it
/// again meanwhile.
static APP: OnceLock<App> = OnceLock::new();

/// Lock `mutex`, even if a thread panicked with it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `action` on the session, then show its new state.
fn with_session<T>(action: impl FnOnce(&mut Session) -> T) -> T {
    let app = APP.get().expect("start() was not called");
    let result = action(&mut lock(&app.session));
    app.changed.set();
    result
}

/// What the window shows, see `State` in Kotlin.
fn state(session: &Session) -> Value {
    let list = session.consoles();
    let consoles: Vec<_> = list
        .sorted()
        .into_iter()
        .map(|(key, row)| {
            let (step, error, help) = match &row.wake {
                WakeState::Idle => (None, None, None),
                WakeState::Running(step) => (Some(*step), None, None),
                WakeState::Failed(WakeError::Forbidden) => (
                    None,
                    Some("This console does not allow being woken up from Spotify.".to_string()),
                    Some(ENABLE_WAKE_HELP),
                ),
                WakeState::Failed(WakeError::Failed(e)) => {
                    (None, Some(format!("Wake-up failed: {e}")), None)
                }
            };
            json!({
                "key": key,
                "name": row.console.name(),
                "ip": row.console.ip.to_string(),
                "status": row.status().text(),
                "on": row.status() == Status::On,
                "restMode": row.status() == Status::RestMode,
                "canWake": row.can_wake(),
                "manual": list.is_manual(row),
                "canRemove": row.can_remove(),
                "step": step,
                "error": error,
                "help": help,
            })
        })
        .collect();
    let addresses: Vec<_> = list
        .without_console()
        .map(|(ip, asked)| json!({ "ip": ip.to_string(), "asked": asked }))
        .collect();
    json!({
        "searched": list.searched,
        "searchError": list.error,
        "configError": session.config_error(),
        "consoles": consoles,
        "addresses": addresses,
        "messages": session.messages(),
    })
}

type Result<T> = std::result::Result<T, jni::errors::Error>;

/// Start looking for consoles, the first time only. Settings are saved in
/// `folder`.
#[jni_mangle("io.github.second_reality.ps5wakeup.Native")]
pub extern "system" fn start<'a>(mut env: EnvUnowned<'a>, _this: JObject<'a>, folder: JString<'a>) {
    env.with_env(|_: &mut Env| -> Result<()> {
        APP.get_or_init(|| App::new(&folder.to_string()))
            .changed
            .set();
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Wait until there is something new, and return the state to show.
#[jni_mangle("io.github.second_reality.ps5wakeup.Native")]
pub extern "system" fn next_state<'a>(mut env: EnvUnowned<'a>, _this: JObject<'a>) -> JString<'a> {
    env.with_env(|env: &mut Env| -> Result<JString<'a>> {
        let app = APP.get().expect("start() was not called");
        app.changed.wait();
        let state = {
            let mut session = lock(&app.session);
            session.update();
            state(&session)
        };
        env.new_string(state.to_string())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Add the address typed by the user. Return an error to show, or an empty
/// string.
#[jni_mangle("io.github.second_reality.ps5wakeup.Native")]
pub extern "system" fn add<'a>(
    mut env: EnvUnowned<'a>,
    _this: JObject<'a>,
    address: JString<'a>,
) -> JString<'a> {
    env.with_env(|env: &mut Env| -> Result<JString<'a>> {
        let address = address.to_string();
        let error = with_session(|session| session.add(&address)).err();
        env.new_string(error.unwrap_or_default())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Forget an address added by the user.
#[jni_mangle("io.github.second_reality.ps5wakeup.Native")]
pub extern "system" fn remove<'a>(mut env: EnvUnowned<'a>, _this: JObject<'a>, ip: JString<'a>) {
    env.with_env(|_: &mut Env| -> Result<()> {
        if let Ok(ip) = ip.to_string().parse() {
            with_session(|session| session.remove(ip));
        }
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Wake up the console `key`.
#[jni_mangle("io.github.second_reality.ps5wakeup.Native")]
pub extern "system" fn wake<'a>(mut env: EnvUnowned<'a>, _this: JObject<'a>, key: JString<'a>) {
    env.with_env(|_: &mut Env| -> Result<()> {
        let key = key.to_string();
        with_session(|session| session.wake(&key));
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Stop looking for consoles while the application is not visible.
#[jni_mangle("io.github.second_reality.ps5wakeup.Native")]
pub extern "system" fn pause<'a>(mut env: EnvUnowned<'a>, _this: JObject<'a>, paused: jboolean) {
    env.with_env(|_: &mut Env| -> Result<()> {
        with_session(|session| session.pause(paused));
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
