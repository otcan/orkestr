//! Copy under SQLite's Unix VFS locks without opening a pager on the source.
//! A normal read-only SQL connection can still change source WAL-index bytes.
use super::{sidecar, OpenError, OpenResult, Scratch};
use crate::store_diagnostics::SqliteCode;
use crate::StoreError;
use libsqlite3_sys::*;
use std::{
    ffi::{c_void, CString},
    fs::{self, File},
    io::Write,
    path::Path,
    ptr,
};

const WAL_WRITE_LOCK: i32 = 0;
const WAL_CHECKPOINT_LOCK: i32 = 1;

pub(super) fn take(path: &Path) -> OpenResult<Scratch> {
    let scratch = Scratch::new(path.parent().ok_or(StoreError::Invalid)?)?;
    let copied = scratch.0.join("probe.sqlite3");
    let mut uri = url::Url::from_file_path(path).map_err(|_| StoreError::Invalid)?;
    uri.set_query(Some("readonly_shm=1"));
    let uri = CString::new(uri.as_str()).map_err(|_| StoreError::Invalid)?;
    let mut connection = Connection(ptr::null_mut());
    // SAFETY: The URI is NUL terminated, connection is a valid out pointer,
    // and the handle is owned until Connection::drop. We issue no SQL on it.
    check(unsafe {
        sqlite3_open_v2(
            uri.as_ptr(),
            &mut connection.0,
            SQLITE_OPEN_READWRITE
                | SQLITE_OPEN_URI
                | SQLITE_OPEN_NOFOLLOW
                | SQLITE_OPEN_PRIVATECACHE,
            c"unix".as_ptr(),
        )
    })?;
    connection.copy(path, &copied)?;
    Ok(scratch)
}

struct Connection(*mut sqlite3);

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: The handle is owned here, with no pending SQL or users.
        unsafe { sqlite3_close(self.0) };
    }
}

impl Connection {
    fn copy(&self, path: &Path, copied: &Path) -> OpenResult<()> {
        let mut file: *mut sqlite3_file = ptr::null_mut();
        // SAFETY: FILE_POINTER takes the address of a sqlite3_file pointer.
        // The returned pointer and its VFS methods live for this connection.
        unsafe {
            check(sqlite3_file_control(
                self.0,
                c"main".as_ptr(),
                SQLITE_FCNTL_FILE_POINTER,
                ptr::from_mut(&mut file).cast::<c_void>(),
            ))?;
            let Some(file_pointer) = file.as_ref() else {
                return check(SQLITE_CANTOPEN);
            };
            let mut source = LockedSource {
                file,
                methods: &*file_pointer.pMethods,
                mapped: false,
                wal_locks: 0,
            };
            source.lock(path)?;

            // Check under the lock too, in case a journal appeared while
            // preflight was getting to the file. Never recover one in place.
            if sidecar(path, "-journal")
                .try_exists()
                .map_err(OpenError::db)?
            {
                return Err(StoreError::Invalid.into());
            }
            source.copy_main(copied)?;
            match fs::copy(sidecar(path, "-wal"), sidecar(copied, "-wal")) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(OpenError::db(error)),
            }
            Ok(())
        }
    }
}

struct LockedSource<'a> {
    file: *mut sqlite3_file,
    methods: &'a sqlite3_io_methods,
    mapped: bool,
    wal_locks: i32,
}

impl LockedSource<'_> {
    // The main-file lock prevents sidecar deletion. With no other users,
    // an exclusive lock also prevents a new WAL from appearing mid-copy.
    // On a live WAL, freeze writes and checkpoints using SQLite's WAL locks.
    unsafe fn lock(&mut self, path: &Path) -> OpenResult<()> {
        let lock = self.methods.xLock.expect("Unix VFS has xLock");
        check(unsafe { lock(self.file, SQLITE_LOCK_SHARED) })?;
        let exclusive = unsafe { lock(self.file, SQLITE_LOCK_EXCLUSIVE) };
        if exclusive == SQLITE_OK {
            return Ok(());
        }
        if exclusive != SQLITE_BUSY {
            return check(exclusive);
        }

        // Failed exclusive escalation can leave a pending lock. Downgrade
        // before taking WAL locks so new readers can still enter.
        let unlock = self.methods.xUnlock.expect("Unix VFS has xUnlock");
        check(unsafe { unlock(self.file, SQLITE_LOCK_SHARED) })?;
        if !sidecar(path, "-shm").try_exists().map_err(OpenError::db)? {
            return check(SQLITE_BUSY);
        }
        let (Some(map), Some(lock), Some(_)) = (
            self.methods.xShmMap,
            self.methods.xShmLock,
            self.methods.xShmUnmap,
        ) else {
            return check(SQLITE_IOERR_SHMMAP);
        };
        let mut region = ptr::null_mut();
        self.mapped = true;
        // readonly_shm prevents creation/truncation. Do not extend or write
        // to the mapping, even if a same-process connection already has it.
        match unsafe { map(self.file, 0, 32768, 0, &mut region) } {
            SQLITE_OK | SQLITE_READONLY if !region.is_null() => {}
            SQLITE_OK | SQLITE_READONLY | SQLITE_READONLY_CANTINIT => return check(SQLITE_BUSY),
            code => return check(code),
        }
        for slot in [WAL_WRITE_LOCK, WAL_CHECKPOINT_LOCK] {
            check(unsafe { lock(self.file, slot, 1, SQLITE_SHM_LOCK | SQLITE_SHM_SHARED) })?;
            self.wal_locks += 1;
        }
        Ok(())
    }

    unsafe fn copy_main(&self, copied: &Path) -> OpenResult<()> {
        let mut size = 0;
        let size_of = self.methods.xFileSize.expect("Unix VFS has xFileSize");
        let read = self.methods.xRead.expect("Unix VFS has xRead");
        check(unsafe { size_of(self.file, &mut size) })?;
        let mut target = File::create(copied).map_err(OpenError::db)?;
        let mut buffer = vec![0u8; 64 * 1024];
        let mut offset = 0;
        while offset < size {
            let count = (size - offset).min(buffer.len() as i64) as i32;
            // Read through the VFS. Closing an independently opened main-file
            // descriptor would release SQLite's POSIX locks in this process.
            check(unsafe { read(self.file, buffer.as_mut_ptr().cast(), count, offset) })?;
            target
                .write_all(&buffer[..count as usize])
                .map_err(OpenError::db)?;
            offset += i64::from(count);
        }
        Ok(())
    }
}

impl Drop for LockedSource<'_> {
    fn drop(&mut self) {
        if self.mapped {
            // SAFETY: The connection outlives this guard. Release only the
            // locks we acquired, and leave the source sidecar in place.
            unsafe {
                let lock = self.methods.xShmLock.expect("Unix VFS supports WAL");
                for slot in (WAL_WRITE_LOCK..WAL_WRITE_LOCK + self.wal_locks).rev() {
                    lock(self.file, slot, 1, SQLITE_SHM_UNLOCK | SQLITE_SHM_SHARED);
                }
                let unmap = self.methods.xShmUnmap.expect("Unix VFS supports WAL");
                unmap(self.file, 0);
            }
        }
        // Connection::drop closes the VFS handle, releasing the main lock.
    }
}

fn check(code: i32) -> OpenResult<()> {
    match code {
        SQLITE_OK => Ok(()),
        _ => Err(OpenError::from_source(
            SqliteCode(code as u32),
            module_path!(),
        )),
    }
}
