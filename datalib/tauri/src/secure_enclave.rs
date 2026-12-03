//! The Secure Enclave half of an encrypted library (`encrypted.rs`): a key
//! made in the Mac's security chip, which the chip uses only after Touch
//! ID or the login password, and the passphrase sealed to it.
//!
//! The key is kept nowhere but in `unlock.json`: what the chip hands back
//! is the key encrypted by the chip itself, which only this Mac's chip can
//! use. So nothing goes in the keychain, and deleting the library's folder
//! deletes the key.

use crate::encrypted::Unlock;
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFError, CFNumber, CFRetained, CFString, CFType,
};
use objc2_local_authentication::LAContext;
use objc2_security::{
    kSecAttrAccessControl, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, kSecAttrIsPermanent,
    kSecAttrKeyClass, kSecAttrKeyClassPrivate, kSecAttrKeySizeInBits, kSecAttrKeyType,
    kSecAttrKeyTypeECSECPrimeRandom, kSecAttrTokenID, kSecAttrTokenIDSecureEnclave,
    kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM, kSecPrivateKeyAttrs,
    kSecUseAuthenticationContext, SecAccessControl, SecAccessControlCreateFlags, SecKey,
};
use std::ptr::{self, NonNull};

/// The attribute that holds the chip's encryption of a Secure Enclave key:
/// `kSecAttrTokenOID`, declared in Security's private `SecItemPriv.h`, which
/// CryptoKit's `dataRepresentation` reads and writes too. A key made from
/// it without this attribute is a new key, not the one that was made.
const TOKEN_OBJECT_ID: &str = "toid";

#[derive(Debug)]
pub enum UnsealError {
    /// The person pressed Cancel, or the prompt was taken away.
    Canceled,
    Failed(String),
}

/// Make a key in the Secure Enclave that asks for Touch ID or the login
/// password before each use (`.userPresence`: a Mac without Touch ID can
/// use it, and adding a fingerprint does not lock anyone out), and seal
/// `passphrase` to it. Making the key and sealing ask nothing.
pub fn seal_with_new_key(passphrase: &[u8]) -> Result<Unlock, String> {
    let access = access_control()?;
    // SAFETY, here and below: the Security framework's constants are
    // immutable `CFString`s it initializes before any call can reach them.
    let private_attrs = CFDictionary::<CFString, CFType>::from_slices(
        unsafe { &[kSecAttrIsPermanent, kSecAttrAccessControl] },
        &[cf(CFBoolean::new(false)), cf(&*access)],
    );
    let bits = CFNumber::new_i32(256);
    let params = CFDictionary::<CFString, CFType>::from_slices(
        unsafe {
            &[
                kSecAttrKeyType,
                kSecAttrKeySizeInBits,
                kSecAttrTokenID,
                kSecPrivateKeyAttrs,
            ]
        },
        &[
            cf(unsafe { kSecAttrKeyTypeECSECPrimeRandom }),
            cf(&*bits),
            cf(unsafe { kSecAttrTokenIDSecureEnclave }),
            cf(&*private_attrs),
        ],
    );
    let mut error: *mut CFError = ptr::null_mut();
    let key = unsafe { SecKey::new_random_key(params.as_opaque(), &mut error) }
        .ok_or_else(|| format!("the Secure Enclave made no key: {}", error_text(error)))?;
    let attrs = unsafe { key.attributes() }.ok_or("the Secure Enclave key has no attributes")?;
    let attrs: &CFDictionary<CFString, CFType> = unsafe { attrs.cast_unchecked() };
    let secure_enclave_key = attrs
        .get(&CFString::from_str(TOKEN_OBJECT_ID))
        .and_then(|v| v.downcast_ref::<CFData>().map(|d| d.to_vec()))
        .ok_or("the Secure Enclave key came back without its token object id")?;
    let public = unsafe { key.public_key() }.ok_or("the Secure Enclave key has no public key")?;
    let sealed = unsafe {
        public.encrypted_data(
            kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM,
            &CFData::from_bytes(passphrase),
            &mut error,
        )
    }
    .ok_or_else(|| format!("could not seal the passphrase: {}", error_text(error)))?;
    Ok(Unlock {
        secure_enclave_key,
        sealed_passphrase: sealed.to_vec(),
    })
}

/// The passphrase, once the person has touched the sensor or typed their
/// password. macOS's prompt names this program, then says `reason`.
/// Blocks until they answer: never call it on the main thread.
pub fn unseal(unlock: &Unlock, reason: &str) -> Result<Vec<u8>, UnsealError> {
    let context = unsafe { LAContext::new() };
    unsafe { context.setLocalizedReason(&objc2_foundation::NSString::from_str(reason)) };
    // SAFETY: an `LAContext` is an Objective-C object, and every
    // Objective-C object is a `CFType` (toll-free bridging); the dictionary
    // retains it.
    let context_cf: &CFType = unsafe { &*(&*context as *const LAContext as *const CFType) };
    let object_id = CFData::from_bytes(&unlock.secure_enclave_key);
    let object_id_key = CFString::from_str(TOKEN_OBJECT_ID);
    let attrs = CFDictionary::<CFString, CFType>::from_slices(
        unsafe {
            &[
                kSecAttrKeyType,
                kSecAttrKeyClass,
                kSecAttrTokenID,
                &object_id_key,
                kSecUseAuthenticationContext,
            ]
        },
        &[
            cf(unsafe { kSecAttrKeyTypeECSECPrimeRandom }),
            cf(unsafe { kSecAttrKeyClassPrivate }),
            cf(unsafe { kSecAttrTokenIDSecureEnclave }),
            cf(&*object_id),
            context_cf,
        ],
    );
    let mut error: *mut CFError = ptr::null_mut();
    let key = unsafe { SecKey::with_data(&CFData::from_bytes(&[]), attrs.as_opaque(), &mut error) }
        .ok_or_else(|| {
            UnsealError::Failed(format!(
                "this Mac's Secure Enclave does not hold the library's key: {}",
                error_text(error)
            ))
        })?;
    let plain = unsafe {
        key.decrypted_data(
            kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM,
            &CFData::from_bytes(&unlock.sealed_passphrase),
            &mut error,
        )
    };
    match plain {
        Some(p) => Ok(p.to_vec()),
        None => {
            let (code, text) = take_error(error);
            // `errSecUserCanceled`, or LocalAuthentication's user, system
            // and app cancels.
            match code {
                Some(-128 | -2 | -4 | -9) => Err(UnsealError::Canceled),
                _ => Err(UnsealError::Failed(text)),
            }
        }
    }
}

fn access_control() -> Result<CFRetained<SecAccessControl>, String> {
    let mut error: *mut CFError = ptr::null_mut();
    unsafe {
        SecAccessControl::with_flags(
            None,
            cf(kSecAttrAccessibleWhenUnlockedThisDeviceOnly),
            SecAccessControlCreateFlags::PrivateKeyUsage | SecAccessControlCreateFlags::UserPresence,
            &mut error,
        )
    }
    .ok_or_else(|| format!("no access control: {}", error_text(error)))
}

fn cf<T: AsRef<CFType> + ?Sized>(value: &T) -> &CFType {
    value.as_ref()
}

fn error_text(error: *mut CFError) -> String {
    take_error(error).1
}

/// The error's code and what it says, releasing it.
fn take_error(error: *mut CFError) -> (Option<isize>, String) {
    let Some(error) = NonNull::new(error) else {
        return (None, "no error given".into());
    };
    let error = unsafe { CFRetained::from_raw(error) };
    let code = error.code();
    let text = match error.description() {
        Some(text) => format!("{text} ({code})"),
        None => format!("error {code}"),
    };
    (Some(code), text)
}
