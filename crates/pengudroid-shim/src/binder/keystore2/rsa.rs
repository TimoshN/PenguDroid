//! Host OpenSSL RSA key-pair and RSA-OAEP support for the software Keystore2.
//!
//! Private keys never leave the app-scoped PenguDroid store. OpenSSL is loaded
//! dynamically so the existing AES-only installations retain their dependency
//! behaviour and so both OpenSSL 1.1 and 3.x can be used.

use std::ffi::{c_int, c_long, c_void, CString};
use std::sync::LazyLock;

use super::{
    crypto_symbol, error, Result, KEYMINT_VERIFICATION_FAILED, RESPONSE_INVALID_ARGUMENT,
    RESPONSE_SYSTEM_ERROR, RESPONSE_VALUE_CORRUPTED,
};

const EVP_PKEY_RSA: c_int = 6;
const EVP_PKEY_OP_KEYGEN: c_int = 1 << 2;
const EVP_PKEY_OP_TYPE_CRYPT: c_int = (1 << 9) | (1 << 10);
const EVP_PKEY_CTRL_RSA_PADDING: c_int = 0x1000 + 1;
const EVP_PKEY_CTRL_RSA_KEYGEN_BITS: c_int = 0x1000 + 3;
const EVP_PKEY_CTRL_RSA_MGF1_MD: c_int = 0x1000 + 5;
const EVP_PKEY_CTRL_RSA_OAEP_MD: c_int = 0x1000 + 9;
const RSA_PKCS1_OAEP_PADDING: c_int = 4;
const MBSTRING_ASC: c_int = 0x1001;

pub(super) const DIGEST_SHA1: i32 = 2;
pub(super) const DIGEST_SHA256: i32 = 4;
pub(super) const DIGEST_SHA512: i32 = 6;

struct RsaCrypto {
    _handle: usize,
    ctx_new_id: unsafe extern "C" fn(c_int, *mut c_void) -> *mut c_void,
    ctx_new: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void,
    ctx_free: unsafe extern "C" fn(*mut c_void),
    ctx_ctrl: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, *mut c_void) -> c_int,
    keygen_init: unsafe extern "C" fn(*mut c_void) -> c_int,
    keygen: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int,
    pkey_free: unsafe extern "C" fn(*mut c_void),
    private_der: unsafe extern "C" fn(*const c_void, *mut *mut u8) -> c_int,
    private_from_der:
        unsafe extern "C" fn(c_int, *mut *mut c_void, *mut *const u8, c_long) -> *mut c_void,
    encrypt_init: unsafe extern "C" fn(*mut c_void) -> c_int,
    decrypt_init: unsafe extern "C" fn(*mut c_void) -> c_int,
    encrypt: unsafe extern "C" fn(*mut c_void, *mut u8, *mut usize, *const u8, usize) -> c_int,
    decrypt: unsafe extern "C" fn(*mut c_void, *mut u8, *mut usize, *const u8, usize) -> c_int,
    sha1: unsafe extern "C" fn() -> *const c_void,
    sha256: unsafe extern "C" fn() -> *const c_void,
    sha512: unsafe extern "C" fn() -> *const c_void,
    x509_new: unsafe extern "C" fn() -> *mut c_void,
    x509_free: unsafe extern "C" fn(*mut c_void),
    x509_set_version: unsafe extern "C" fn(*mut c_void, c_long) -> c_int,
    x509_get_serial_number: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    asn1_integer_set: unsafe extern "C" fn(*mut c_void, c_long) -> c_int,
    x509_get_not_before: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    x509_get_not_after: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    x509_gmtime_adj: unsafe extern "C" fn(*mut c_void, c_long) -> *mut c_void,
    x509_get_subject_name: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    x509_name_add_entry: unsafe extern "C" fn(
        *mut c_void,
        *const libc::c_char,
        c_int,
        *const u8,
        c_int,
        c_int,
        c_int,
    ) -> c_int,
    x509_set_issuer_name: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    x509_set_pubkey: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    x509_sign: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void) -> c_int,
    x509_der: unsafe extern "C" fn(*const c_void, *mut *mut u8) -> c_int,
}

impl RsaCrypto {
    fn load() -> std::result::Result<Self, String> {
        let candidates: &[&str] = if cfg!(target_arch = "aarch64") {
            &[
                "/usr/lib/libcrypto.so.1.1",
                "/lib64/libcrypto.so.3",
                "libcrypto.so.1.1",
                "libcrypto.so.3",
            ]
        } else {
            &[
                "/usr/lib/x86_64-linux-gnu/libcrypto.so.3",
                "/usr/lib/libcrypto.so.1.1",
                "/lib64/libcrypto.so.3",
                "libcrypto.so.3",
                "libcrypto.so.1.1",
            ]
        };
        for candidate in candidates {
            let path = CString::new(*candidate).unwrap();
            let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                continue;
            }
            let loaded = unsafe {
                Ok(Self {
                    _handle: handle as usize,
                    ctx_new_id: crypto_symbol(handle, "EVP_PKEY_CTX_new_id")?,
                    ctx_new: crypto_symbol(handle, "EVP_PKEY_CTX_new")?,
                    ctx_free: crypto_symbol(handle, "EVP_PKEY_CTX_free")?,
                    ctx_ctrl: crypto_symbol(handle, "EVP_PKEY_CTX_ctrl")?,
                    keygen_init: crypto_symbol(handle, "EVP_PKEY_keygen_init")?,
                    keygen: crypto_symbol(handle, "EVP_PKEY_keygen")?,
                    pkey_free: crypto_symbol(handle, "EVP_PKEY_free")?,
                    private_der: crypto_symbol(handle, "i2d_PrivateKey")?,
                    private_from_der: crypto_symbol(handle, "d2i_PrivateKey")?,
                    encrypt_init: crypto_symbol(handle, "EVP_PKEY_encrypt_init")?,
                    decrypt_init: crypto_symbol(handle, "EVP_PKEY_decrypt_init")?,
                    encrypt: crypto_symbol(handle, "EVP_PKEY_encrypt")?,
                    decrypt: crypto_symbol(handle, "EVP_PKEY_decrypt")?,
                    sha1: crypto_symbol(handle, "EVP_sha1")?,
                    sha256: crypto_symbol(handle, "EVP_sha256")?,
                    sha512: crypto_symbol(handle, "EVP_sha512")?,
                    x509_new: crypto_symbol(handle, "X509_new")?,
                    x509_free: crypto_symbol(handle, "X509_free")?,
                    x509_set_version: crypto_symbol(handle, "X509_set_version")?,
                    x509_get_serial_number: crypto_symbol(handle, "X509_get_serialNumber")?,
                    asn1_integer_set: crypto_symbol(handle, "ASN1_INTEGER_set")?,
                    x509_get_not_before: crypto_symbol(handle, "X509_get0_notBefore")?,
                    x509_get_not_after: crypto_symbol(handle, "X509_get0_notAfter")?,
                    x509_gmtime_adj: crypto_symbol(handle, "X509_gmtime_adj")?,
                    x509_get_subject_name: crypto_symbol(handle, "X509_get_subject_name")?,
                    x509_name_add_entry: crypto_symbol(handle, "X509_NAME_add_entry_by_txt")?,
                    x509_set_issuer_name: crypto_symbol(handle, "X509_set_issuer_name")?,
                    x509_set_pubkey: crypto_symbol(handle, "X509_set_pubkey")?,
                    x509_sign: crypto_symbol(handle, "X509_sign")?,
                    x509_der: crypto_symbol(handle, "i2d_X509")?,
                })
            };
            if loaded.is_ok() {
                return loaded;
            }
        }
        Err("host OpenSSL RSA unavailable".into())
    }
}

static CRYPTO: LazyLock<std::result::Result<RsaCrypto, String>> = LazyLock::new(RsaCrypto::load);

struct Pkey(*mut c_void);
impl Drop for Pkey {
    fn drop(&mut self) {
        if let Ok(crypto) = &*CRYPTO {
            unsafe { (crypto.pkey_free)(self.0) }
        }
    }
}

struct Context(*mut c_void);
impl Drop for Context {
    fn drop(&mut self) {
        if let Ok(crypto) = &*CRYPTO {
            unsafe { (crypto.ctx_free)(self.0) }
        }
    }
}

struct Certificate(*mut c_void);
impl Drop for Certificate {
    fn drop(&mut self) {
        if let Ok(crypto) = &*CRYPTO {
            unsafe { (crypto.x509_free)(self.0) }
        }
    }
}

fn unavailable<T>() -> Result<T> {
    error(RESPONSE_SYSTEM_ERROR, "host OpenSSL RSA unavailable")
}

pub(super) fn generate(bits: i32) -> Result<(Vec<u8>, Vec<u8>)> {
    if !matches!(bits, 2048 | 3072 | 4096) {
        return error(RESPONSE_INVALID_ARGUMENT, "unsupported RSA key size");
    }
    let crypto = match CRYPTO.as_ref() {
        Ok(crypto) => crypto,
        Err(_) => return unavailable(),
    };
    let context = Context(unsafe { (crypto.ctx_new_id)(EVP_PKEY_RSA, std::ptr::null_mut()) });
    if context.0.is_null() {
        return error(
            RESPONSE_SYSTEM_ERROR,
            "OpenSSL RSA context allocation failed",
        );
    }
    let mut raw_key = std::ptr::null_mut();
    if unsafe {
        (crypto.keygen_init)(context.0) != 1
            || (crypto.ctx_ctrl)(
                context.0,
                EVP_PKEY_RSA,
                EVP_PKEY_OP_KEYGEN,
                EVP_PKEY_CTRL_RSA_KEYGEN_BITS,
                bits,
                std::ptr::null_mut(),
            ) != 1
            || (crypto.keygen)(context.0, &mut raw_key) != 1
    } {
        return error(RESPONSE_SYSTEM_ERROR, "OpenSSL RSA key generation failed");
    }
    let key = Pkey(raw_key);

    let private_length = unsafe { (crypto.private_der)(key.0, std::ptr::null_mut()) };
    if private_length <= 0 {
        return error(
            RESPONSE_SYSTEM_ERROR,
            "OpenSSL RSA private-key encoding failed",
        );
    }
    let mut private = vec![0u8; private_length as usize];
    let mut private_pointer = private.as_mut_ptr();
    if unsafe { (crypto.private_der)(key.0, &mut private_pointer) } != private_length {
        private.fill(0);
        return error(
            RESPONSE_SYSTEM_ERROR,
            "OpenSSL RSA private-key encoding failed",
        );
    }

    let certificate = Certificate(unsafe { (crypto.x509_new)() });
    if certificate.0.is_null() {
        return error(
            RESPONSE_SYSTEM_ERROR,
            "OpenSSL certificate allocation failed",
        );
    }
    let common_name = b"PenguDroid software key";
    let field = CString::new("CN").unwrap();
    let subject = unsafe { (crypto.x509_get_subject_name)(certificate.0) };
    if subject.is_null()
        || unsafe {
            (crypto.x509_set_version)(certificate.0, 2) != 1
                || (crypto.asn1_integer_set)((crypto.x509_get_serial_number)(certificate.0), 1) != 1
                || (crypto.x509_gmtime_adj)((crypto.x509_get_not_before)(certificate.0), -300)
                    .is_null()
                || (crypto.x509_gmtime_adj)(
                    (crypto.x509_get_not_after)(certificate.0),
                    20 * 365 * 24 * 60 * 60,
                )
                .is_null()
                || (crypto.x509_name_add_entry)(
                    subject,
                    field.as_ptr(),
                    MBSTRING_ASC,
                    common_name.as_ptr(),
                    common_name.len() as c_int,
                    0,
                    0,
                ) != 1
                || (crypto.x509_set_issuer_name)(certificate.0, subject) != 1
                || (crypto.x509_set_pubkey)(certificate.0, key.0) != 1
                || (crypto.x509_sign)(certificate.0, key.0, (crypto.sha256)()) <= 0
        }
    {
        return error(
            RESPONSE_SYSTEM_ERROR,
            "OpenSSL certificate generation failed",
        );
    }
    let certificate_length = unsafe { (crypto.x509_der)(certificate.0, std::ptr::null_mut()) };
    if certificate_length <= 0 {
        return error(RESPONSE_SYSTEM_ERROR, "OpenSSL certificate encoding failed");
    }
    let mut certificate_der = vec![0u8; certificate_length as usize];
    let mut certificate_pointer = certificate_der.as_mut_ptr();
    if unsafe { (crypto.x509_der)(certificate.0, &mut certificate_pointer) } != certificate_length {
        return error(RESPONSE_SYSTEM_ERROR, "OpenSSL certificate encoding failed");
    }
    Ok((private, certificate_der))
}

fn digest(crypto: &RsaCrypto, digest: i32) -> Result<*const c_void> {
    let function = match digest {
        DIGEST_SHA1 => crypto.sha1,
        DIGEST_SHA256 => crypto.sha256,
        DIGEST_SHA512 => crypto.sha512,
        _ => return error(RESPONSE_INVALID_ARGUMENT, "unsupported RSA-OAEP digest"),
    };
    Ok(unsafe { function() })
}

pub(super) fn oaep(
    private_der: &[u8],
    input: &[u8],
    encrypt: bool,
    digest_id: i32,
    mgf1_digest_id: i32,
) -> Result<Vec<u8>> {
    if private_der.len() > c_long::MAX as usize {
        return error(RESPONSE_INVALID_ARGUMENT, "RSA private key is too large");
    }
    let crypto = match CRYPTO.as_ref() {
        Ok(crypto) => crypto,
        Err(_) => return unavailable(),
    };
    let mut der_pointer = private_der.as_ptr();
    let key = Pkey(unsafe {
        (crypto.private_from_der)(
            EVP_PKEY_RSA,
            std::ptr::null_mut(),
            &mut der_pointer,
            private_der.len() as c_long,
        )
    });
    if key.0.is_null() {
        return error(
            RESPONSE_VALUE_CORRUPTED,
            "stored RSA private key is invalid",
        );
    }
    let context = Context(unsafe { (crypto.ctx_new)(key.0, std::ptr::null_mut()) });
    if context.0.is_null() {
        return error(
            RESPONSE_SYSTEM_ERROR,
            "OpenSSL RSA context allocation failed",
        );
    }
    let init = if encrypt {
        crypto.encrypt_init
    } else {
        crypto.decrypt_init
    };
    let oaep_digest = digest(crypto, digest_id)?;
    let mgf1_digest = digest(crypto, mgf1_digest_id)?;
    if unsafe {
        init(context.0) != 1
            || (crypto.ctx_ctrl)(
                context.0,
                EVP_PKEY_RSA,
                EVP_PKEY_OP_TYPE_CRYPT,
                EVP_PKEY_CTRL_RSA_PADDING,
                RSA_PKCS1_OAEP_PADDING,
                std::ptr::null_mut(),
            ) != 1
            || (crypto.ctx_ctrl)(
                context.0,
                EVP_PKEY_RSA,
                EVP_PKEY_OP_TYPE_CRYPT,
                EVP_PKEY_CTRL_RSA_OAEP_MD,
                0,
                oaep_digest as *mut c_void,
            ) != 1
            || (crypto.ctx_ctrl)(
                context.0,
                EVP_PKEY_RSA,
                EVP_PKEY_OP_TYPE_CRYPT,
                EVP_PKEY_CTRL_RSA_MGF1_MD,
                0,
                mgf1_digest as *mut c_void,
            ) != 1
    } {
        return error(
            RESPONSE_SYSTEM_ERROR,
            "OpenSSL RSA-OAEP initialization failed",
        );
    }
    let crypt = if encrypt {
        crypto.encrypt
    } else {
        crypto.decrypt
    };
    let mut output_length = 0usize;
    if unsafe {
        crypt(
            context.0,
            std::ptr::null_mut(),
            &mut output_length,
            input.as_ptr(),
            input.len(),
        )
    } != 1
    {
        return error(RESPONSE_SYSTEM_ERROR, "OpenSSL RSA-OAEP size query failed");
    }
    let mut output = vec![0u8; output_length];
    if unsafe {
        crypt(
            context.0,
            output.as_mut_ptr(),
            &mut output_length,
            input.as_ptr(),
            input.len(),
        )
    } != 1
    {
        output.fill(0);
        if encrypt {
            return error(RESPONSE_INVALID_ARGUMENT, "RSA-OAEP encryption failed");
        }
        return error(KEYMINT_VERIFICATION_FAILED, "RSA-OAEP decryption failed");
    }
    output.truncate(output_length);
    Ok(output)
}
