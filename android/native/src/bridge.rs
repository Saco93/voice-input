//! Owned handles keep a late microphone read/final response from targeting a new session.
use std::{
    collections::HashMap,
    ptr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};

use jni::{
    JNIEnv,
    objects::{JObject, JShortArray, JString},
    sys::{JNI_TRUE, jboolean, jint, jlong, jstring},
};

use crate::Session;

struct Entry {
    session: Mutex<Session>,
    cancelled: Arc<AtomicBool>,
}

fn entries() -> &'static Mutex<HashMap<jlong, Arc<Entry>>> {
    static ENTRIES: OnceLock<Mutex<HashMap<jlong, Arc<Entry>>>> = OnceLock::new();
    ENTRIES.get_or_init(Mutex::default)
}

fn lookup(id: jlong) -> Option<Arc<Entry>> {
    entries().lock().ok()?.get(&id).cloned()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_voiceinput_NativeEngine_start(
    mut env: JNIEnv,
    _: JObject,
    config: JString,
    alibaba: JString,
    chat: jboolean,
) -> jlong {
    let mut start = || -> Option<jlong> {
        let config: String = env.get_string(&config).ok()?.into();
        let alibaba: String = env.get_string(&alibaba).ok()?.into();
        let session = Session::start(&config, &alibaba, chat == JNI_TRUE).ok()?;
        static NEXT: AtomicI64 = AtomicI64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let entry = Entry {
            cancelled: session.abort_flag(),
            session: Mutex::new(session),
        };
        entries().lock().ok()?.insert(id, Arc::new(entry));
        Some(id)
    };
    start().unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_voiceinput_NativeEngine_append(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    pcm: JShortArray,
    count: jint,
) -> jboolean {
    let append = || -> Option<()> {
        let entry = lookup(handle)?;
        if entry.cancelled.load(Ordering::Acquire)
            || !(1..=16_000).contains(&count)
            || count > env.get_array_length(&pcm).ok()?
        {
            return None;
        }
        let mut samples = vec![0; count as usize];
        env.get_short_array_region(&pcm, 0, &mut samples).ok()?;
        entry.session.lock().ok()?.append(&samples).ok()
    };
    append().is_some().into()
}

fn result_string(env: &JNIEnv, value: Option<String>) -> jstring {
    value
        .and_then(|s| env.new_string(s).ok())
        .map_or(ptr::null_mut(), |s| s.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_voiceinput_NativeEngine_preview(
    env: JNIEnv,
    _: JObject,
    id: jlong,
) -> jstring {
    result_string(
        &env,
        lookup(id).and_then(|e| e.session.lock().ok()?.preview()),
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_voiceinput_NativeEngine_finish(
    env: JNIEnv,
    _: JObject,
    id: jlong,
) -> jstring {
    result_string(
        &env,
        lookup(id).and_then(|e| e.session.lock().ok()?.finish().ok()),
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_voiceinput_NativeEngine_close(
    _: JNIEnv,
    _: JObject,
    id: jlong,
) {
    let removed = entries().lock().ok().and_then(|mut map| map.remove(&id));
    if let Some(entry) = removed {
        // finish() may be waiting on network I/O. Never wait for its mutex to invalidate a handle.
        entry.cancelled.store(true, Ordering::Release);
    }
}
