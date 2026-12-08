//! Security keys (FIDO2), such as a YubiKey, through the system's libfido2.
//!
//! The library is loaded only when a key is used, so that the programs run
//! without it. A key gives 32 secret bytes for a credential made on it and a
//! salt (the `hmac-secret` extension), only after its PIN and a touch.
//!
//! Credentials are not stored on the key: whoever keeps their ids asks for
//! them again. They are made so that the key refuses them without the PIN.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::OnceLock;

use anyhow::{anyhow, bail, ensure, Context, Result};
use wayrecall_core::account::{Account, NewKey, SealedAccount};
use zeroize::Zeroizing;

/// Opens the account with the key plugged in, if it is one of the account's.
/// `touch` is called when the key waits to be touched.
pub fn unlock(sealed: &SealedAccount, pin: &str, touch: &mut dyn FnMut()) -> Result<Account> {
    let mut sealed = sealed.clone();
    let (ids, salt) = sealed.key_request()?;
    ensure!(
        !ids.is_empty(),
        "no security key opens this archive: add one with `wayrecall key add`"
    );
    let ids: Vec<&[u8]> = ids.iter().map(Vec::as_slice).collect();
    let (which, secret) = secret(pin, &ids, &salt, touch)?;
    sealed.unlock_with_key(which, &secret)
}

/// Lets the key plugged in open the account: two touches, one to make the
/// credential and one to read its secret. Only `sealed` changes: save it.
pub fn add(
    account: &Account,
    sealed: &mut SealedAccount,
    name: &str,
    pin: &str,
    touch: &mut dyn FnMut(),
) -> Result<()> {
    let (_, salt) = sealed.key_request()?;
    let credential = create(pin, &format!("wayrecall: {}", name.trim()), touch)?;
    let (_, secret) = secret(pin, &[&credential], &salt, touch)?;
    account.add_key(
        sealed,
        NewKey {
            name: name.to_owned(),
            credential,
            secret,
        },
    )
}

/// Never change it: credentials made for one are refused for any other.
pub const RP: &str = "io.github.morrolinux.wayrecall";

/// A key found on this PC.
#[derive(Clone, Debug)]
pub struct Found {
    pub path: String,
    pub product: String,
}

/// Security keys plugged in.
pub fn keys() -> Result<Vec<Found>> {
    let api = api()?;
    Ok(manifest(api)?
        .into_iter()
        .map(|(path, product)| Found {
            path: path.to_string_lossy().into_owned(),
            product,
        })
        .collect())
}

/// Makes a credential on the only key plugged in, asking for a touch.
/// `name` is what the key may show of it.
pub fn create(pin: &str, name: &str, touch: &mut dyn FnMut()) -> Result<Vec<u8>> {
    let api = api()?;
    let found = manifest(api)?;
    let (path, _) = match found.as_slice() {
        [] => bail!("no security key found: plug one in"),
        [one] => one,
        _ => bail!(
            "{} security keys are plugged in: leave only the one to add",
            found.len()
        ),
    };
    let dev = Dev::open(api, path)?;
    dev.check()?;
    let cred = Handle::new(api.fido_cred_new, api.fido_cred_free)?;
    let pin = c_string(pin)?;
    let rp = CString::new(RP)?;
    let user = CString::new(name).context("a name without NUL")?;
    let user_id: [u8; 32] = random()?;
    let hash: [u8; 32] = random()?;
    let protect = dev.supports_protection();
    unsafe {
        ok(api, (api.fido_cred_set_type)(cred.0, COSE_ES256))?;
        ok(
            api,
            (api.fido_cred_set_clientdata_hash)(cred.0, hash.as_ptr(), hash.len()),
        )?;
        ok(
            api,
            (api.fido_cred_set_rp)(cred.0, rp.as_ptr(), rp.as_ptr()),
        )?;
        ok(
            api,
            (api.fido_cred_set_user)(
                cred.0,
                user_id.as_ptr(),
                user_id.len(),
                user.as_ptr(),
                user.as_ptr(),
                std::ptr::null(),
            ),
        )?;
        let mut extensions = EXT_HMAC_SECRET;
        if protect {
            extensions |= EXT_CRED_PROTECT;
            ok(api, (api.fido_cred_set_prot)(cred.0, CRED_PROT_UV_REQUIRED))?;
        }
        ok(api, (api.fido_cred_set_extensions)(cred.0, extensions))?;
        // Not resident: it takes no room on the key.
        ok(api, (api.fido_cred_set_rk)(cred.0, OPT_FALSE))?;
        touch();
        ok(
            api,
            (api.fido_dev_make_cred)(dev.0, cred.0, pin.as_ptr().cast()),
        )?;
        let id = slice(
            (api.fido_cred_id_ptr)(cred.0),
            (api.fido_cred_id_len)(cred.0),
        );
        ensure!(!id.is_empty(), "the key gave no credential");
        Ok(id.to_vec())
    }
}

/// The secret of one of `credentials`, from the first key plugged in that
/// holds one, after a touch. Returns which credential it was.
pub fn secret(
    pin: &str,
    credentials: &[&[u8]],
    salt: &[u8; 32],
    touch: &mut dyn FnMut(),
) -> Result<(usize, Zeroizing<[u8; 32]>)> {
    ensure!(
        !credentials.is_empty(),
        "no security key opens this archive"
    );
    let api = api()?;
    let found = manifest(api)?;
    ensure!(!found.is_empty(), "no security key found: plug one in");
    let pin = c_string(pin)?;
    let mut last = None;
    for (path, _) in &found {
        let dev = Dev::open(api, path)?;
        if let Err(e) = dev.check() {
            last = Some(e);
            continue;
        }
        match dev.assert(pin.as_ptr().cast(), credentials, salt, touch) {
            Err(Failed(NO_CREDENTIALS)) => {
                last = Some(anyhow!("this security key does not open this archive"))
            }
            Err(Failed(code)) => return Err(error(api, code)),
            Ok(found) => return Ok(found),
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("no security key found: plug one in")))
}

const COSE_ES256: c_int = -7;
const EXT_HMAC_SECRET: c_int = 0x01;
const EXT_CRED_PROTECT: c_int = 0x02;
const CRED_PROT_UV_REQUIRED: c_int = 0x03;
const OPT_FALSE: c_int = 1;
const OPT_TRUE: c_int = 2;

const OK: c_int = 0x00;
const OPERATION_DENIED: c_int = 0x27;
const UNSUPPORTED_OPTION: c_int = 0x2b;
const NO_CREDENTIALS: c_int = 0x2e;
const USER_ACTION_TIMEOUT: c_int = 0x2f;
const PIN_INVALID: c_int = 0x31;
const PIN_BLOCKED: c_int = 0x32;
const PIN_AUTH_BLOCKED: c_int = 0x34;
const PIN_NOT_SET: c_int = 0x35;
const PIN_POLICY_VIOLATION: c_int = 0x37;
const ACTION_TIMEOUT: c_int = 0x3a;
const UV_BLOCKED: c_int = 0x3c;

/// Said so that a person knows what to do.
fn error(api: &Api, code: c_int) -> anyhow::Error {
    match code {
        PIN_INVALID => anyhow!("wrong PIN of the security key"),
        PIN_AUTH_BLOCKED => {
            anyhow!("too many wrong PINs: unplug the security key and plug it in again")
        }
        PIN_BLOCKED | UV_BLOCKED => {
            anyhow!("the security key is blocked: its PIN was wrong too many times")
        }
        PIN_NOT_SET => anyhow!("the security key has no PIN: set one first"),
        PIN_POLICY_VIOLATION => anyhow!("the PIN does not fit the security key's rules"),
        NO_CREDENTIALS => anyhow!("this security key does not open this archive"),
        USER_ACTION_TIMEOUT | ACTION_TIMEOUT => anyhow!("the security key was not touched in time"),
        OPERATION_DENIED => anyhow!("refused on the security key"),
        UNSUPPORTED_OPTION => anyhow!("the security key cannot do what is needed"),
        _ => {
            let text = unsafe { CStr::from_ptr((api.fido_strerr)(code)) };
            anyhow!("security key: {}", text.to_string_lossy())
        }
    }
}

struct Failed(c_int);

fn ok(api: &Api, code: c_int) -> Result<()> {
    if code == OK {
        Ok(())
    } else {
        Err(error(api, code))
    }
}

fn c_string(pin: &str) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(!pin.is_empty(), "the PIN of the security key is needed");
    ensure!(!pin.contains('\0'), "a PIN without NUL");
    let mut bytes = Zeroizing::new(Vec::with_capacity(pin.len() + 1));
    bytes.extend_from_slice(pin.as_bytes());
    bytes.push(0);
    Ok(bytes)
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    getrandom::fill(&mut out).map_err(|e| anyhow!("random: {e}"))?;
    Ok(out)
}

unsafe fn slice<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(ptr, len)
    }
}

/// Paths and names of the FIDO devices plugged in.
fn manifest(api: &Api) -> Result<Vec<(CString, String)>> {
    const MAX: usize = 16;
    unsafe {
        let list = (api.fido_dev_info_new)(MAX);
        ensure!(!list.is_null(), "out of memory");
        let mut count = 0;
        let code = (api.fido_dev_info_manifest)(list, MAX, &mut count);
        let mut found = Vec::new();
        if code == OK {
            for i in 0..count {
                let info = (api.fido_dev_info_ptr)(list, i);
                let path = (api.fido_dev_info_path)(info);
                if path.is_null() {
                    continue;
                }
                let product = (api.fido_dev_info_product_string)(info);
                let product = if product.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(product).to_string_lossy().into_owned()
                };
                found.push((CStr::from_ptr(path).to_owned(), product));
            }
        }
        let mut list = list;
        (api.fido_dev_info_free)(&mut list, MAX);
        ok(api, code)?;
        Ok(found)
    }
}

/// An open device; closed when dropped.
struct Dev<'a>(*mut c_void, &'a Api);

impl<'a> Dev<'a> {
    fn open(api: &'a Api, path: &CStr) -> Result<Self> {
        unsafe {
            let dev = (api.fido_dev_new)();
            ensure!(!dev.is_null(), "out of memory");
            let dev = Self(dev, api);
            ok(api, (api.fido_dev_open)(dev.0, path.as_ptr()))
                .with_context(|| format!("opening {}", path.to_string_lossy()))?;
            // A touch is waited for this long, at most.
            (api.fido_dev_set_timeout)(dev.0, 30_000);
            Ok(dev)
        }
    }

    /// The key must be FIDO2, give secrets and have a PIN.
    fn check(&self) -> Result<()> {
        let api = self.1;
        unsafe {
            ensure!(
                (api.fido_dev_is_fido2)(self.0),
                "this security key is too old: it does not speak FIDO2"
            );
            ensure!(
                self.extensions()?.iter().any(|e| e == "hmac-secret"),
                "this security key cannot give secrets (hmac-secret)"
            );
            ensure!(
                (api.fido_dev_has_pin)(self.0),
                "the security key has no PIN: set one first, for example with \
                 `ykman fido access change-pin`"
            );
        }
        Ok(())
    }

    fn supports_protection(&self) -> bool {
        unsafe { (self.1.fido_dev_supports_cred_prot)(self.0) }
    }

    fn extensions(&self) -> Result<Vec<String>> {
        let api = self.1;
        let info = Handle::new(api.fido_cbor_info_new, api.fido_cbor_info_free)?;
        unsafe {
            ok(api, (api.fido_dev_get_cbor_info)(self.0, info.0))?;
            let ptr = (api.fido_cbor_info_extensions_ptr)(info.0);
            let len = (api.fido_cbor_info_extensions_len)(info.0);
            if ptr.is_null() {
                return Ok(Vec::new());
            }
            Ok(std::slice::from_raw_parts(ptr, len)
                .iter()
                .filter(|p| !p.is_null())
                .map(|p| CStr::from_ptr(*p).to_string_lossy().into_owned())
                .collect())
        }
    }

    fn assert(
        &self,
        pin: *const c_char,
        credentials: &[&[u8]],
        salt: &[u8; 32],
        touch: &mut dyn FnMut(),
    ) -> Result<(usize, Zeroizing<[u8; 32]>), Failed> {
        let api = self.1;
        let assert =
            Handle::new(api.fido_assert_new, api.fido_assert_free).map_err(|_| Failed(-9))?;
        let rp = CString::new(RP).map_err(|_| Failed(-7))?;
        let hash: [u8; 32] = random().map_err(|_| Failed(-9))?;
        let step = |code: c_int| {
            if code == OK {
                Ok(())
            } else {
                Err(Failed(code))
            }
        };
        unsafe {
            step((api.fido_assert_set_clientdata_hash)(
                assert.0,
                hash.as_ptr(),
                hash.len(),
            ))?;
            step((api.fido_assert_set_rp)(assert.0, rp.as_ptr()))?;
            for id in credentials {
                step((api.fido_assert_allow_cred)(
                    assert.0,
                    id.as_ptr(),
                    id.len(),
                ))?;
            }
            step((api.fido_assert_set_extensions)(assert.0, EXT_HMAC_SECRET))?;
            step((api.fido_assert_set_hmac_salt)(
                assert.0,
                salt.as_ptr(),
                salt.len(),
            ))?;
            step((api.fido_assert_set_up)(assert.0, OPT_TRUE))?;
            touch();
            step((api.fido_dev_get_assert)(self.0, assert.0, pin))?;
            if (api.fido_assert_count)(assert.0) != 1 {
                return Err(Failed(NO_CREDENTIALS));
            }
            let id = slice(
                (api.fido_assert_id_ptr)(assert.0, 0),
                (api.fido_assert_id_len)(assert.0, 0),
            );
            let which = credentials
                .iter()
                .position(|c| *c == id)
                .ok_or(Failed(NO_CREDENTIALS))?;
            let out = slice(
                (api.fido_assert_hmac_secret_ptr)(assert.0, 0),
                (api.fido_assert_hmac_secret_len)(assert.0, 0),
            );
            let mut secret = Zeroizing::new([0; 32]);
            if out.len() != 32 {
                return Err(Failed(UNSUPPORTED_OPTION));
            }
            secret.copy_from_slice(out);
            Ok((which, secret))
        }
    }
}

impl Drop for Dev<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.1.fido_dev_close)(self.0);
            (self.1.fido_dev_free)(&mut self.0);
        }
    }
}

/// A libfido2 object, freed when dropped.
struct Handle(*mut c_void, unsafe extern "C" fn(*mut *mut c_void));

impl Handle {
    fn new(
        new: unsafe extern "C" fn() -> *mut c_void,
        free: unsafe extern "C" fn(*mut *mut c_void),
    ) -> Result<Self> {
        let ptr = unsafe { new() };
        ensure!(!ptr.is_null(), "out of memory");
        Ok(Self(ptr, free))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { (self.1)(&mut self.0) }
    }
}

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// The functions of libfido2 used here.
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            /// # Safety
            /// The types above must be those of libfido2's headers.
            unsafe fn load() -> Result<Self, String> {
                let handle = libc::dlopen(c"libfido2.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if handle.is_null() {
                    return Err("security keys need libfido2: install it (libfido2 on Fedora, \
                                libfido2-1 on Debian and Ubuntu)".into());
                }
                // Never closed: the functions stay valid as long as the process.
                Ok(Self {
                    $($name: {
                        let symbol = libc::dlsym(handle, concat!(stringify!($name), "\0").as_ptr().cast());
                        if symbol.is_null() {
                            return Err(format!("libfido2 is too old: it lacks {}", stringify!($name)));
                        }
                        std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(symbol)
                    },)*
                })
            }
        }
    };
}

api! {
    fido_init: fn(c_int);
    fido_strerr: fn(c_int) -> *const c_char;

    fido_dev_info_new: fn(usize) -> *mut c_void;
    fido_dev_info_manifest: fn(*mut c_void, usize, *mut usize) -> c_int;
    fido_dev_info_ptr: fn(*const c_void, usize) -> *const c_void;
    fido_dev_info_path: fn(*const c_void) -> *const c_char;
    fido_dev_info_product_string: fn(*const c_void) -> *const c_char;
    fido_dev_info_free: fn(*mut *mut c_void, usize);

    fido_dev_new: fn() -> *mut c_void;
    fido_dev_open: fn(*mut c_void, *const c_char) -> c_int;
    fido_dev_close: fn(*mut c_void) -> c_int;
    fido_dev_free: fn(*mut *mut c_void);
    fido_dev_set_timeout: fn(*mut c_void, c_int) -> c_int;
    fido_dev_is_fido2: fn(*const c_void) -> bool;
    fido_dev_has_pin: fn(*const c_void) -> bool;
    fido_dev_supports_cred_prot: fn(*const c_void) -> bool;

    fido_cbor_info_new: fn() -> *mut c_void;
    fido_cbor_info_free: fn(*mut *mut c_void);
    fido_dev_get_cbor_info: fn(*mut c_void, *mut c_void) -> c_int;
    fido_cbor_info_extensions_ptr: fn(*const c_void) -> *const *const c_char;
    fido_cbor_info_extensions_len: fn(*const c_void) -> usize;

    fido_cred_new: fn() -> *mut c_void;
    fido_cred_free: fn(*mut *mut c_void);
    fido_cred_set_type: fn(*mut c_void, c_int) -> c_int;
    fido_cred_set_clientdata_hash: fn(*mut c_void, *const u8, usize) -> c_int;
    fido_cred_set_rp: fn(*mut c_void, *const c_char, *const c_char) -> c_int;
    fido_cred_set_user: fn(*mut c_void, *const u8, usize, *const c_char, *const c_char, *const c_char) -> c_int;
    fido_cred_set_extensions: fn(*mut c_void, c_int) -> c_int;
    fido_cred_set_prot: fn(*mut c_void, c_int) -> c_int;
    fido_cred_set_rk: fn(*mut c_void, c_int) -> c_int;
    fido_dev_make_cred: fn(*mut c_void, *mut c_void, *const c_char) -> c_int;
    fido_cred_id_ptr: fn(*const c_void) -> *const u8;
    fido_cred_id_len: fn(*const c_void) -> usize;

    fido_assert_new: fn() -> *mut c_void;
    fido_assert_free: fn(*mut *mut c_void);
    fido_assert_set_clientdata_hash: fn(*mut c_void, *const u8, usize) -> c_int;
    fido_assert_set_rp: fn(*mut c_void, *const c_char) -> c_int;
    fido_assert_allow_cred: fn(*mut c_void, *const u8, usize) -> c_int;
    fido_assert_set_extensions: fn(*mut c_void, c_int) -> c_int;
    fido_assert_set_hmac_salt: fn(*mut c_void, *const u8, usize) -> c_int;
    fido_assert_set_up: fn(*mut c_void, c_int) -> c_int;
    fido_dev_get_assert: fn(*mut c_void, *mut c_void, *const c_char) -> c_int;
    fido_assert_count: fn(*const c_void) -> usize;
    fido_assert_id_ptr: fn(*const c_void, usize) -> *const u8;
    fido_assert_id_len: fn(*const c_void, usize) -> usize;
    fido_assert_hmac_secret_ptr: fn(*const c_void, usize) -> *const u8;
    fido_assert_hmac_secret_len: fn(*const c_void, usize) -> usize;
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let api = Api::load()?;
        (api.fido_init)(0);
        Ok(api)
    })
    .as_ref()
    .map_err(|e| anyhow!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The error codes written here are libfido2's, where it is installed.
    #[test]
    fn codes_match_the_library() {
        let Ok(api) = api() else {
            eprintln!("libfido2 is not installed: nothing checked");
            return;
        };
        for (code, name) in [
            (OPERATION_DENIED, "FIDO_ERR_OPERATION_DENIED"),
            (UNSUPPORTED_OPTION, "FIDO_ERR_UNSUPPORTED_OPTION"),
            (NO_CREDENTIALS, "FIDO_ERR_NO_CREDENTIALS"),
            (USER_ACTION_TIMEOUT, "FIDO_ERR_USER_ACTION_TIMEOUT"),
            (PIN_INVALID, "FIDO_ERR_PIN_INVALID"),
            (PIN_BLOCKED, "FIDO_ERR_PIN_BLOCKED"),
            (PIN_AUTH_BLOCKED, "FIDO_ERR_PIN_AUTH_BLOCKED"),
            (PIN_NOT_SET, "FIDO_ERR_PIN_NOT_SET"),
            (PIN_POLICY_VIOLATION, "FIDO_ERR_PIN_POLICY_VIOLATION"),
            (ACTION_TIMEOUT, "FIDO_ERR_ACTION_TIMEOUT"),
            (UV_BLOCKED, "FIDO_ERR_UV_BLOCKED"),
        ] {
            let text = unsafe { CStr::from_ptr((api.fido_strerr)(code)) };
            assert_eq!(text.to_str().unwrap(), name);
        }
    }

    /// With a key plugged in: `cargo test -p wayrecall-fido -- --ignored`,
    /// with its PIN in WAYRECALL_TEST_PIN. Asks for three touches.
    #[test]
    #[ignore = "needs a security key and its PIN"]
    fn a_credential_gives_the_same_secret_again() {
        let pin = std::env::var("WAYRECALL_TEST_PIN").expect("WAYRECALL_TEST_PIN");
        let mut touch = || eprintln!("touch the key");
        let id = create(&pin, "wayrecall test", &mut touch).unwrap();
        let salt = [7; 32];
        let (which, a) = secret(&pin, &[b"not this".as_slice(), &id], &salt, &mut touch).unwrap();
        assert_eq!(which, 1);
        let (_, b) = secret(&pin, &[&id], &salt, &mut touch).unwrap();
        assert_eq!(*a, *b);
        let (_, other) = secret(&pin, &[&id], &[8; 32], &mut touch).unwrap();
        assert_ne!(*a, *other);
    }
}
