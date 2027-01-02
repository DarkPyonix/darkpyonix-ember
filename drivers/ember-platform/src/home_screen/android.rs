//! Android's home screen: `ShortcutManager`, called through the Kotlin object
//! `dev.darkpyonix.ember.HomeScreen` of the client's Android project. A thread of Rust finds no class
//! of the app by name, so the object hands itself over ([`attach`]).

use std::io;
use std::sync::{Mutex, OnceLock};

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};

use super::{HomeScreen, Shortcut};

static SYSTEM: OnceLock<(JavaVM, GlobalRef)> = OnceLock::new();
/// What [`HomeScreen::pin`] runs when the user takes the shortcut.
static TAKEN: Mutex<Option<fn()>> = Mutex::new(None);

pub(super) struct Android;

pub(super) fn attached() -> bool {
    SYSTEM.get().is_some()
}

/// `HomeScreen.attach`.
#[export_name = "Java_dev_darkpyonix_ember_HomeScreen_attach"]
extern "system" fn attach(env: JNIEnv, class: JClass) {
    match env.get_java_vm().and_then(|vm| Ok((vm, env.new_global_ref(&class)?))) {
        // A second Activity of the process attaches the same class.
        Ok(system) => drop(SYSTEM.set(system)),
        Err(e) => eprintln!("the home screen cannot be reached: {e}"),
    }
}

/// `HomeScreen.taken`.
#[export_name = "Java_dev_darkpyonix_ember_HomeScreen_taken"]
extern "system" fn taken(_env: JNIEnv, _class: JClass) {
    let run = *TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(run) = run {
        run();
    }
}

/// `HomeScreen.tapped`.
#[export_name = "Java_dev_darkpyonix_ember_HomeScreen_tapped"]
extern "system" fn tapped(mut env: JNIEnv, _class: JClass, address: JString) {
    let address: Option<String> = env.get_string(&address).ok().map(Into::into);
    if let Some(address) = address {
        super::tapped(address);
    }
}

/// Runs `f` with the Kotlin object's class. An exception of the system's is an error.
fn call<T>(f: impl FnOnce(&mut JNIEnv, &JClass) -> jni::errors::Result<T>) -> io::Result<T> {
    let (vm, class) = SYSTEM.get().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "the home screen is not attached"))?;
    let mut env = vm.attach_current_thread().map_err(io::Error::other)?;
    let result = f(&mut env, class.as_obj().into());
    if env.exception_check().unwrap_or(false) {
        // Written to the system's log.
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    result.map_err(io::Error::other)
}

impl HomeScreen for Android {
    fn can_pin(&self) -> bool {
        call(|env, class| env.call_static_method(class, "canPin", "()Z", &[])?.z()).unwrap_or(false)
    }

    fn held(&self) -> io::Result<Vec<String>> {
        // App ids hold no space (`app_entry::valid_id`).
        let ids = call(|env, class| {
            let ids = JString::from(env.call_static_method(class, "held", "()Ljava/lang/String;", &[])?.l()?);
            let ids: String = env.get_string(&ids)?.into();
            Ok(ids)
        })?;
        Ok(ids.split_whitespace().map(str::to_owned).collect())
    }

    fn pin(&self, shortcut: &Shortcut, taken: fn()) -> io::Result<()> {
        *TAKEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(taken);
        let icon = shortcut.icon.as_ref().map(|path| path.to_string_lossy());
        call(|env, class| {
            let text = |s: &str| env.new_string(s);
            let given = [
                text(&shortcut.id)?,
                text(&shortcut.label)?,
                text(shortcut.action)?,
                text(shortcut.package)?,
                text(shortcut.class)?,
                text(&shortcut.data)?,
            ];
            let icon = match &icon {
                Some(path) => JObject::from(text(path)?),
                None => JObject::null(),
            };
            let mut args: Vec<JValue> = given.iter().map(|s| JValue::Object(s)).collect();
            args.push(JValue::Object(&icon));
            let string = "Ljava/lang/String;";
            env.call_static_method(class, "pin", format!("({})V", string.repeat(args.len())), &args)?.v()
        })
    }

    fn disable(&self, id: &str, message: &str) -> io::Result<()> {
        call(|env, class| {
            let (id, message) = (env.new_string(id)?, env.new_string(message)?);
            let args = [JValue::Object(&id), JValue::Object(&message)];
            env.call_static_method(class, "disable", "(Ljava/lang/String;Ljava/lang/String;)V", &args)?.v()
        })
    }
}
