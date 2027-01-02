//! The extension's settings, all under the reserved prefix `wasmer.`.

use std::ffi::{CStr, CString, c_char, c_void};

use pgrx::guc::{GucCheckError, GucContext, GucFlags, GucRegistry, GucSetting};
use pgrx::{pg_guard, pg_sys};

/// `wasmer.module` tags the functions `wasmer.new_instance` generates, with a `SET` clause that
/// holds the id of their module: `wasmer.remove_module` finds them by it, in `pg_proc.proconfig`.
/// Nothing reads its value.
static MODULE: GucSetting<Option<CString>> = GucSetting::<Option<CString>>::new(None);

/// Declares the settings and reserves their prefix, once per backend, when the library is loaded.
///
/// Before that, Postgres takes a `wasmer.*` setting as a placeholder, unchecked. A session's first
/// call of a generated function applies the tag before it loads the library, and the declaration
/// then takes the placeholder over. After it, a `wasmer.*` name not declared here is an ERROR.
pub(crate) fn init() {
    // SAFETY: called from `_PG_init`; `check_module` is guarded.
    unsafe {
        GucRegistry::define_string_guc_with_hooks(
            c"wasmer.module",
            c"Id of the module whose function sets it.",
            c"Set by the functions wasmer.new_instance generates, so that wasmer.remove_module can \
              find them. Not meant to be set otherwise.",
            &MODULE,
            // The generated functions are created and called by any role with USAGE on wasmer.
            GucContext::Userset,
            GucFlags::NO_SHOW_ALL | GucFlags::DISALLOW_IN_FILE,
            Some(check_module),
            None,
            None,
        );
        pg_sys::MarkGUCPrefixReserved(c"wasmer".as_ptr());
    }
}

/// Accepts an id as `uuid::text` prints it, the only form `wasmer.remove_module` matches, or
/// NULL, the default that `RESET` restores. A value stored before the library was loaded, as a
/// placeholder, is checked only at the next call that applies it.
#[pg_guard]
unsafe extern "C-unwind" fn check_module(
    newval: *mut *mut c_char,
    _extra: *mut *mut c_void,
    _source: pg_sys::GucSource::Type,
) -> bool {
    // SAFETY: Postgres passes a valid pointer to the new value, itself NULL or a C string.
    let value = unsafe { *newval };
    if value.is_null() {
        return true;
    }
    let value = unsafe { CStr::from_ptr(value) }.to_bytes();
    // Runs on every call of a generated function: no allocation.
    let canonical = uuid::Uuid::try_parse_ascii(value).is_ok_and(|id| {
        let mut canonical = uuid::Uuid::encode_buffer();
        id.hyphenated().encode_lower(&mut canonical).as_bytes() == value
    });
    if canonical {
        return true;
    }
    // SAFETY: called as a check hook.
    unsafe {
        GucCheckError::default()
            .with_detail(
                "It must be a module id, as uuid::text prints it: lowercase, with hyphens.",
            )
            .apply();
    }
    false
}
