//! Minimal, read-only adapter for the SQLite library already shipped with Windows.
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::Path,
    ptr,
};

#[link(name = "winsqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        out: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut c_void,
        sql: *const c_char,
        len: c_int,
        statement: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_step(statement: *mut c_void) -> c_int;
    fn sqlite3_finalize(statement: *mut c_void) -> c_int;
    fn sqlite3_column_text(statement: *mut c_void, col: c_int) -> *const c_char;
    fn sqlite3_column_int64(statement: *mut c_void, col: c_int) -> i64;
    fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
}

pub struct Db(*mut c_void);
impl Drop for Db {
    fn drop(&mut self) {
        unsafe {
            sqlite3_close(self.0);
        }
    }
}

pub struct Row(*mut c_void);
impl Drop for Row {
    fn drop(&mut self) {
        unsafe {
            sqlite3_finalize(self.0);
        }
    }
}
impl Row {
    pub fn text(&self, col: i32) -> Option<String> {
        let p = unsafe { sqlite3_column_text(self.0, col) };
        if p.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        }
    }
    pub fn int(&self, col: i32) -> i64 {
        unsafe { sqlite3_column_int64(self.0, col) }
    }
}

impl Db {
    pub fn open(path: &Path) -> Option<Self> {
        let filename = CString::new(path.to_str()?).ok()?;
        let mut p = ptr::null_mut();
        let rc = unsafe { sqlite3_open_v2(filename.as_ptr(), &mut p, 1, ptr::null()) }; // SQLITE_OPEN_READONLY
        if p.is_null() {
            return None;
        }
        let db = Self(p);
        if rc != 0 {
            return None;
        }
        unsafe {
            sqlite3_busy_timeout(db.0, 50);
        }
        Some(db)
    }
    pub fn query<T>(&self, sql: &CStr, mut map: impl FnMut(&Row) -> Option<T>) -> Option<Vec<T>> {
        let mut p = ptr::null_mut();
        if unsafe { sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut p, ptr::null_mut()) } != 0
            || p.is_null()
        {
            return None;
        }
        let row = Row(p);
        let mut out = Vec::new();
        loop {
            match unsafe { sqlite3_step(row.0) } {
                100 => {
                    if let Some(value) = map(&row) {
                        out.push(value);
                    }
                }
                101 => return Some(out),
                _ => return None,
            }
        }
    }
    pub fn data_version(&self) -> Option<i64> {
        self.query(c"PRAGMA data_version", |r| Some(r.int(0)))?
            .first()
            .copied()
    }
}
