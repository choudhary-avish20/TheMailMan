//! Minimal connection to the system SQLite library for the local sync milestone.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    io,
    path::Path,
    ptr::{self, NonNull},
};

type RowCallback =
    unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int;

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open(filename: *const c_char, db: *mut *mut c_void) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_busy_timeout(db: *mut c_void, milliseconds: c_int) -> c_int;
    fn sqlite3_errmsg(db: *mut c_void) -> *const c_char;
    fn sqlite3_exec(
        db: *mut c_void,
        sql: *const c_char,
        callback: Option<RowCallback>,
        context: *mut c_void,
        error: *mut *mut c_char,
    ) -> c_int;
}

pub(crate) struct Connection(NonNull<c_void>);

impl Connection {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let path = CString::new(path.as_os_str().as_encoded_bytes())?;
        let mut handle = ptr::null_mut();
        // SQLite returns a handle to close even on most open errors.
        let status = unsafe { sqlite3_open(path.as_ptr(), &mut handle) };
        let connection = Self(NonNull::new(handle).ok_or_else(|| {
            io::Error::other(format!("SQLite did not allocate a connection ({status})"))
        })?);
        connection.check(status)?;
        connection.check(unsafe { sqlite3_busy_timeout(connection.0.as_ptr(), 5000) })?;
        Ok(connection)
    }

    pub(crate) fn execute(&self, sql: &str) -> io::Result<()> {
        let sql = CString::new(sql)?;
        // The SQL string and connection remain valid through this synchronous call.
        self.check(unsafe {
            sqlite3_exec(
                self.0.as_ptr(),
                sql.as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })
    }

    pub(crate) fn integers(&self, sql: &str) -> io::Result<Vec<i64>> {
        let sql = CString::new(sql)?;
        let mut rows = Vec::new();
        // SQLite calls collect_integer synchronously with this exclusive context.
        self.check(unsafe {
            sqlite3_exec(
                self.0.as_ptr(),
                sql.as_ptr(),
                Some(collect_integer),
                ptr::from_mut(&mut rows).cast(),
                ptr::null_mut(),
            )
        })?;
        Ok(rows)
    }

    fn check(&self, status: c_int) -> io::Result<()> {
        if status == 0 {
            return Ok(());
        }
        // SQLite owns the error string, so copy it before the next call.
        let error = unsafe { CStr::from_ptr(sqlite3_errmsg(self.0.as_ptr())) };
        Err(io::Error::other(format!(
            "SQLite ({status}): {}",
            error.to_string_lossy()
        )))
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // sqlite3_exec finalizes its statements before returning.
        unsafe { sqlite3_close(self.0.as_ptr()) };
    }
}

unsafe extern "C" fn collect_integer(
    context: *mut c_void,
    columns: c_int,
    values: *mut *mut c_char,
    _names: *mut *mut c_char,
) -> c_int {
    if columns != 1 {
        return 1;
    }
    // SQLite supplies one pointer per column, with null denoting SQL NULL.
    let value = unsafe { *values };
    if value.is_null() {
        return 1;
    }
    let Ok(value) = unsafe { CStr::from_ptr(value) }
        .to_string_lossy()
        .parse::<i64>()
    else {
        return 1;
    };
    // The caller passed its Vec<i64> as the callback context.
    unsafe { &mut *context.cast::<Vec<i64>>() }.push(value);
    0
}
