use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI64, Ordering},
};

use anyhow::{Context, Result, ensure};
use jni::{
    JNIEnv, JavaVM,
    errors::{Error, JniError},
    objects::{GlobalRef, JByteArray, JObject, JString, JValue},
    sys::{jboolean, jint, jlong},
};
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use crate::runtime::{self, Android, Command, Data, Queued};

const NOT_AVAILABLE: jint = -1;
const INVALID_INPUT: jint = -2;
const BUSY: jint = -3;
const SCREEN_REQUIRED: jint = -4;
const MAX_STORE: usize = 4 * 1024 * 1024;
static NEXT: AtomicI64 = AtomicI64::new(1);
static INSTANCE: Mutex<Option<Instance>> = Mutex::new(None);

struct Instance {
    id: jlong,
    closing: Arc<AtomicBool>,
    queue: Option<mpsc::Sender<Queued>>,
    screen: watch::Sender<u64>,
    experimental: bool,
    cancel_login: Arc<AtomicBool>,
}

struct Host {
    vm: JavaVM,
    callback: GlobalRef,
}

impl Host {
    fn call<T>(&self, f: impl FnOnce(&mut JNIEnv) -> jni::errors::Result<T>) -> Result<T> {
        let mut env = self.vm.attach_current_thread()?;
        let ret = env.with_local_frame(16, |env| {
            let result = f(env);
            if env.exception_check()? {
                env.exception_clear()?;
                return Err(jni::errors::Error::JavaException);
            }
            result
        });
        ret.context("android_callback")
    }
}

impl Data {
    fn storage_id(self) -> jint {
        match self {
            Self::Session => 1,
            Self::Inbox => 2,
            Self::Limits => 3,
            Self::Device => 4,
        }
    }
}

impl Android for Host {
    fn event(&self, name: &str, fields: serde_json::Value, bytes: Option<&[u8]>) {
        let _ = self.call(|env| {
            let name = env.new_string(name)?;
            let fields = env.new_string(fields.to_string())?;
            let array = match bytes {
                Some(data) => JObject::from(env.byte_array_from_slice(data)?),
                None => JObject::null(),
            };
            env.call_method(
                &self.callback,
                "onNativeEvent",
                "(Ljava/lang/String;Ljava/lang/String;[B)V",
                &[
                    JValue::Object(&name),
                    JValue::Object(&fields),
                    JValue::Object(&array),
                ],
            )?;
            Ok(())
        });
    }

    fn load(&self, kind: Data) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let bytes = self.call(|env| {
            let value = env
                .call_method(
                    &self.callback,
                    "loadNativeData",
                    "(I)[B",
                    &[JValue::Int(kind.storage_id())],
                )?
                .l()?;
            if value.is_null() {
                return Ok(None);
            }
            let array = JByteArray::from(value);
            let length = env.get_array_length(&array)? as usize;
            if length > MAX_STORE {
                return Err(jni::errors::Error::JavaException);
            }
            let result = env.convert_byte_array(&array).map(Zeroizing::new);
            for offset in (0..length).step_by(4096) {
                let blank = [0_i8; 4096];
                env.set_byte_array_region(
                    &array,
                    offset as jint,
                    &blank[..(length - offset).min(blank.len())],
                )?;
            }
            result.map(Some)
        })?;
        Ok(bytes)
    }

    fn save(&self, kind: Data, bytes: &[u8]) -> Result<()> {
        ensure!(bytes.len() <= MAX_STORE, "android_storage_limit");
        let saved = self.call(|env| {
            let array = env.byte_array_from_slice(bytes)?;
            env.call_method(
                &self.callback,
                "saveNativeData",
                "(I[B)Z",
                &[JValue::Int(kind.storage_id()), JValue::Object(&array)],
            )?
            .z()
        })?;
        ensure!(saved, "android_storage_write");
        Ok(())
    }

    fn diagnostic(&self) -> (bool, bool) {
        let detached = || {
            matches!(
                self.vm.get_env(),
                Err(Error::JniCall(JniError::ThreadDetached))
            )
        };
        let before = detached();
        let storage = self
            .call(|env| {
                env.call_method(&self.callback, "runNativeStorageDiagnostics", "()Z", &[])?
                    .z()
            })
            .unwrap_or(false);
        (before && detached(), storage)
    }
}

fn start(env: &JNIEnv, callback: JObject, experimental: bool) -> Result<jlong> {
    ensure!(!callback.is_null(), "android_host");
    let mut current = INSTANCE
        .lock()
        .map_err(|_| anyhow::anyhow!("instance_lock"))?;
    ensure!(current.is_none(), "instance_busy");
    let vm = env.get_java_vm()?;
    let host = Arc::new(Host {
        vm,
        callback: env.new_global_ref(callback)?,
    });
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (queue, incoming) = mpsc::channel(8);
    let (screen, screen_changes) = watch::channel(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let closing = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closing);
    *current = Some(Instance {
        id,
        closing,
        queue: Some(queue),
        screen,
        experimental,
        cancel_login: Arc::new(AtomicBool::new(false)),
    });
    let thread = std::thread::Builder::new()
        .name("maimai-native".into())
        .spawn(move || {
            let result = rt.block_on(runtime::run(
                host.clone(),
                incoming,
                screen_changes,
                flag.clone(),
                experimental,
            ));
            if result.is_err() && !flag.load(Ordering::Acquire) {
                host.event(
                    "status",
                    serde_json::json!({"code":"native_unavailable"}),
                    None,
                );
            }
            drop(rt);
            drop(host);
            if let Ok(mut current) = INSTANCE.lock() {
                *current = None;
            }
        });
    if let Err(error) = thread {
        *current = None;
        return Err(error.into());
    }
    Ok(id)
}

fn enqueue(id: jlong, command: Command) -> jint {
    let Ok(current) = INSTANCE.lock() else {
        return NOT_AVAILABLE;
    };
    let Some(instance) = current
        .as_ref()
        .filter(|instance| instance.id == id && instance.queue.is_some())
    else {
        return NOT_AVAILABLE;
    };
    let epoch = if instance.experimental && command.needs_screen() {
        let epoch = *instance.screen.borrow();
        if epoch % 2 == 0 {
            return SCREEN_REQUIRED;
        }
        Some(epoch)
    } else {
        None
    };
    let Some(queue) = instance.queue.as_ref() else {
        return NOT_AVAILABLE;
    };
    match queue.try_send(Queued { command, epoch }) {
        Ok(()) => 0,
        Err(mpsc::error::TrySendError::Full(_)) => BUSY,
        Err(mpsc::error::TrySendError::Closed(_)) => NOT_AVAILABLE,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeCreate(
    env: JNIEnv,
    _: JObject,
    host: JObject,
    experimental: jboolean,
) -> jlong {
    start(&env, host, experimental == 1).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeClose(
    _: JNIEnv,
    _: JObject,
    id: jlong,
) {
    if let Ok(mut current) = INSTANCE.lock()
        && let Some(instance) = current.as_mut().filter(|i| i.id == id)
    {
        instance.closing.store(true, Ordering::Release);
        instance.cancel_login.store(true, Ordering::Release);
        instance.screen.send_modify(|epoch| {
            if *epoch % 2 == 1 {
                *epoch = epoch.wrapping_add(1);
            }
        });
        instance.queue = None;
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeSetForeground(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    foreground: jboolean,
) -> jint {
    let Ok(current) = INSTANCE.lock() else {
        return NOT_AVAILABLE;
    };
    let Some(instance) = current
        .as_ref()
        .filter(|item| item.id == id && item.queue.is_some())
    else {
        return NOT_AVAILABLE;
    };
    instance.screen.send_if_modified(|epoch| {
        if (*epoch % 2 == 1) == (foreground == 1) {
            return false;
        }
        *epoch = epoch.wrapping_add(1);
        true
    });
    0
}

macro_rules! entry {
    ($name:ident, $command:expr) => {
        #[unsafe(no_mangle)]
        pub extern "system" fn $name(_: JNIEnv, _: JObject, id: jlong) -> jint {
            enqueue(id, $command)
        }
    };
}

entry!(
    Java_app_maimai_qr_NativeBridge_nativeRestoreSession,
    Command::Restore
);
entry!(
    Java_app_maimai_qr_NativeBridge_nativeOfflineDiagnostics,
    Command::Diagnostic
);

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeStartLogin(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    confirmed: jboolean,
) -> jint {
    if confirmed != 1 {
        return INVALID_INPUT;
    }
    let Ok(mut current) = INSTANCE.lock() else {
        return NOT_AVAILABLE;
    };
    let Some(instance) = current.as_mut().filter(|instance| instance.id == id) else {
        return NOT_AVAILABLE;
    };
    let Some(queue) = instance.queue.as_ref() else {
        return NOT_AVAILABLE;
    };
    let epoch = *instance.screen.borrow();
    if instance.experimental && epoch % 2 == 0 {
        return SCREEN_REQUIRED;
    }
    if Arc::strong_count(&instance.cancel_login) > 1 {
        return BUSY;
    }
    let token = Arc::new(AtomicBool::new(false));
    match queue.try_send(Queued {
        command: Command::Login(token.clone()),
        epoch: instance.experimental.then_some(epoch),
    }) {
        Ok(()) => {
            instance.cancel_login = token;
            0
        }
        Err(mpsc::error::TrySendError::Full(_)) => BUSY,
        Err(mpsc::error::TrySendError::Closed(_)) => NOT_AVAILABLE,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeCancel(
    _: JNIEnv,
    _: JObject,
    id: jlong,
) -> jint {
    let Ok(current) = INSTANCE.lock() else {
        return NOT_AVAILABLE;
    };
    let Some(instance) = current.as_ref().filter(|i| i.id == id && i.queue.is_some()) else {
        return NOT_AVAILABLE;
    };
    instance.cancel_login.store(true, Ordering::Release);
    instance.screen.send_modify(|_| {});
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeLoadOfficialMenu(
    mut env: JNIEnv,
    _: JObject,
    id: jlong,
    account: JString,
) -> jint {
    let Ok(account) = env.get_string(&account).map(String::from) else {
        return INVALID_INPUT;
    };
    if crate::menu::validate_id(&account).is_err() {
        return INVALID_INPUT;
    }
    enqueue(id, Command::Menu(account))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeRequestGameQr(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    generation: jint,
    slot: jint,
    confirmed: jboolean,
) -> jint {
    if generation <= 0 || slot < 0 {
        return INVALID_INPUT;
    }
    enqueue(
        id,
        Command::Click {
            generation: generation as u32,
            slot: slot as u32,
            image_expected: confirmed == 1,
        },
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeFetchImage(
    mut env: JNIEnv,
    _: JObject,
    id: jlong,
    reference: JString,
) -> jint {
    let Ok(reference) = env.get_string(&reference).map(String::from) else {
        return INVALID_INPUT;
    };
    if reference.is_empty()
        || reference.len() > 64
        || !reference.bytes().all(|b| b.is_ascii_digit())
    {
        return INVALID_INPUT;
    }
    enqueue(id, Command::Image(reference))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_maimai_qr_NativeBridge_nativeShowFixture(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    bytes: JByteArray,
) -> jint {
    if !env
        .get_array_length(&bytes)
        .is_ok_and(|n| n > 0 && n as usize <= crate::media::MAX_BYTES)
    {
        return INVALID_INPUT;
    }
    let Ok(bytes) = env.convert_byte_array(bytes) else {
        return INVALID_INPUT;
    };
    enqueue(id, Command::Fixture(bytes))
}
