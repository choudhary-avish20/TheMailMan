//! macOS generic passwords. Keep Security.framework objects inside this module.
use std::{ffi::c_void, io, ptr};

type Ref = *const c_void;
const NOT_FOUND: i32 = -25300;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: Ref;
    static kSecClassGenericPassword: Ref;
    static kSecAttrService: Ref;
    static kSecAttrAccount: Ref;
    static kSecValueData: Ref;
    static kSecReturnData: Ref;
    fn SecItemCopyMatching(query: Ref, result: *mut Ref) -> i32;
    fn SecItemAdd(query: Ref, result: *mut Ref) -> i32;
    fn SecItemDelete(query: Ref) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFBooleanTrue: Ref;
    fn CFStringCreateWithBytes(
        alloc: Ref,
        bytes: *const u8,
        len: isize,
        encoding: u32,
        external: u8,
    ) -> Ref;
    fn CFDataCreate(alloc: Ref, bytes: *const u8, len: isize) -> Ref;
    fn CFDataGetLength(data: Ref) -> isize;
    fn CFDataGetBytePtr(data: Ref) -> *const u8;
    fn CFDictionaryCreate(
        alloc: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: Ref,
        value_callbacks: Ref,
    ) -> Ref;
    fn CFRelease(value: Ref);
}

struct Owned(Ref);
impl Owned {
    // Only used for retained Create/Copy results.
    fn new(value: Ref) -> io::Result<Self> {
        if value.is_null() {
            return Err(io::Error::other("Missing Keychain result"));
        }
        Ok(Self(value))
    }
    fn string(value: &str) -> io::Result<Self> {
        // CFString copies the UTF-8 bytes before returning.
        unsafe {
            Self::new(CFStringCreateWithBytes(
                ptr::null(),
                value.as_ptr(),
                value.len() as isize,
                0x08000100,
                0,
            ))
        }
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

fn check(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "macOS Keychain error (OSStatus {status})"
        )))
    }
}

pub(super) struct Keychain {
    service: Owned,
    account: Owned,
}
impl Keychain {
    pub fn new(provider: &str, username: &str) -> io::Result<Self> {
        if super::account::provider_host(provider).is_none() || username.is_empty() {
            return Err(io::Error::other("Expected a registered remote account"));
        }
        Ok(Self {
            service: Owned::string(&format!("TheMailMan.IMAP.{provider}"))?,
            account: Owned::string(username)?,
        })
    }

    // Core Foundation callbacks retain and compare the string keys by value.
    fn query(&self, extra: Option<(Ref, Ref)>, call: impl FnOnce(Ref) -> i32) -> io::Result<i32> {
        unsafe {
            let (key, value) = extra.unwrap_or((ptr::null(), ptr::null()));
            let keys = [kSecClass, kSecAttrService, kSecAttrAccount, key];
            let values = [
                kSecClassGenericPassword,
                self.service.0,
                self.account.0,
                value,
            ];
            let query = Owned::new(CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                if extra.is_some() { 4 } else { 3 },
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))?;
            Ok(call(query.0))
        }
    }

    pub fn read(&self) -> io::Result<Option<String>> {
        // A single generic password with kSecReturnData yields a retained CFData.
        unsafe {
            let mut result = ptr::null();
            let status = self.query(Some((kSecReturnData, kCFBooleanTrue)), |q| {
                SecItemCopyMatching(q, &mut result)
            })?;
            if status == NOT_FOUND {
                return Ok(None);
            }
            check(status)?;
            let data = Owned::new(result)?;
            let len = CFDataGetLength(data.0);
            let bytes = CFDataGetBytePtr(data.0);
            if len <= 0 || bytes.is_null() {
                return Err(io::Error::other("Empty Keychain password"));
            }
            let slice = std::slice::from_raw_parts(bytes, len as usize);
            std::str::from_utf8(slice)
                .map(|s| Some(s.to_owned()))
                .map_err(|_| io::Error::other("Invalid Keychain password"))
        }
    }

    pub fn save(&self, password: &str) -> io::Result<()> {
        unsafe {
            let data = Owned::new(CFDataCreate(
                ptr::null(),
                password.as_ptr(),
                password.len() as isize,
            ))?;
            check(self.query(Some((kSecValueData, data.0)), |q| {
                SecItemAdd(q, ptr::null_mut())
            })?)
        }
    }

    pub fn forget(&self) -> io::Result<()> {
        let status = self.query(None, |q| unsafe { SecItemDelete(q) })?;
        if status == NOT_FOUND {
            return Ok(());
        }
        check(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "creates and deletes a disposable macOS Keychain item"]
    fn round_trip() -> io::Result<()> {
        let user = format!(
            "test-{}-{:?}@example.invalid",
            std::process::id(),
            std::time::SystemTime::now()
        );
        let item = Keychain::new("icloud", &user)?;
        assert!(item.read()?.is_none());
        item.save("dummy-test-only")?;
        let read = item.read();
        let other = Keychain::new("yahoo", &user)?.read();
        item.forget()?;
        assert_eq!(read?.as_deref(), Some("dummy-test-only"));
        assert!(other?.is_none());
        assert!(item.read()?.is_none());
        item.forget()
    }
}
