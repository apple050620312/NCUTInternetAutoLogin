#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_ncut_mobile::init())
        .run(tauri::generate_context!())
        .expect("Unable to start NCUT app");
}

#[cfg(target_os = "android")]
mod bridge {
    use jni::{
        objects::{JObject, JString},
        sys::{jboolean, jlong, jstring},
        JNIEnv,
    };
    use ncut_core::{parse_portal_address, Engine, LoginBackoff};
    use serde_json::json;
    use std::sync::{Mutex, OnceLock, PoisonError};

    #[no_mangle]
    pub extern "system" fn Java_tw_edu_ncut_autologin_mobile_NativeBridge_tick(
        mut env: JNIEnv,
        _object: JObject,
        username: JString,
        password_supplier: JObject,
        portal_url: JString,
        discovered_portal_url: JString,
        revision: jlong,
        monitoring: jboolean,
    ) -> jstring {
        const UNSTABLE: &str = r#"{"status":"unstable"}"#;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let username: String = env.get_string(&username)?.into();
            let portal_url: String = env.get_string(&portal_url)?.into();
            let discovered_portal_url: String = env.get_string(&discovered_portal_url)?.into();
            static BACKOFF: OnceLock<Mutex<LoginBackoff>> = OnceLock::new();
            let mut backoff = BACKOFF
                .get_or_init(Mutex::default)
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            backoff.sync(revision as u64);
            static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
            let runtime =
                RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("Network runtime"));
            let response = runtime.block_on(async {
                let Ok(engine) = Engine::with_portal(&portal_url, &discovered_portal_url) else {
                    return UNSTABLE.to_owned();
                };
                let result = if password_supplier.is_null() {
                    engine.check().await
                } else {
                    let credentials = || {
                        if username.trim().is_empty() {
                            return None;
                        }
                        let password = read_password(&mut env, &password_supplier)?;
                        Some((username, password))
                    };
                    if monitoring != 0 {
                        engine.monitor(&mut backoff, credentials).await
                    } else {
                        engine.reconnect(credentials).await
                    }
                };
                json!({
                    "status": result.status,
                    "discoveredPortalUrl": result.discovered_portal_url,
                })
                .to_string()
            });
            Ok::<_, jni::errors::Error>(response)
        }));
        let response = match &result {
            Ok(Ok(value)) => value.as_str(),
            _ => UNSTABLE,
        };
        env.new_string(response)
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }

    fn read_password(env: &mut JNIEnv<'_>, supplier: &JObject<'_>) -> Option<String> {
        let result = env
            .call_method(supplier, "call", "()Ljava/lang/Object;", &[])
            .and_then(|value| value.l())
            .and_then(|value| {
                if value.is_null() {
                    return Ok(None);
                }
                let string = JString::from(value);
                env.get_string(&string).map(|value| Some(value.into()))
            });
        match result {
            Ok(password) => password,
            Err(_) => {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                None
            }
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_tw_edu_ncut_autologin_mobile_NativeBridge_normalizePortalUrl(
        mut env: JNIEnv,
        _object: JObject,
        address: JString,
    ) -> jstring {
        let Ok(address) = env.get_string(&address) else {
            return std::ptr::null_mut();
        };
        let address: String = address.into();
        let Ok(portal) = parse_portal_address(&address) else {
            return std::ptr::null_mut();
        };
        env.new_string(portal.map(|url| url.to_string()).unwrap_or_default())
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }
}
