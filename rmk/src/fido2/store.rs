//! Credential storage for the ESP32-C6 FIDO2 authenticator.
//!
//! Only public credential metadata is persisted. Private scalars are derived
//! from the eFuse HMAC key and the opaque key handle, so flash disclosure alone
//! cannot produce a signature.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ops::Range;

use ctap2::{AsyncCredentialStore, Bytes, Credential, CredentialStore, StoreError, Text, UvPolicy};
use embassy_futures::block_on;
use embedded_storage_async::nor_flash::{MultiwriteNorFlash as AsyncMultiwriteNorFlash, NorFlash as AsyncNorFlash};
use sequential_storage::Error as SSError;
use sequential_storage::cache::Cache;
use sequential_storage::cache::key_pointers::ArrayKeyPointers;
use sequential_storage::cache::page_pointers::ArrayPagePointers;
use sequential_storage::cache::page_states::CalculatedPageStates;
use sequential_storage::map::{Key as MapKey, MapConfig, MapStorage, PostcardValue, SerializationError};

/// Maximum number of credentials kept in the dedicated FIDO flash partition.
pub const MAX_CREDENTIALS: u16 = 16;
/// Scratch buffer for one serialized credential.
const BUFFER_SIZE: usize = 1024;

type FidoCache = Cache<CalculatedPageStates, ArrayPagePointers<32>, ArrayKeyPointers<FidoKey, 32>, FidoKey>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum FidoKey {
    Credential(u16),
    SignCount,
    RandomCounter,
}

impl MapKey for FidoKey {
    fn serialize_into(&self, buffer: &mut [u8]) -> Result<usize, SerializationError> {
        postcard::to_slice(self, buffer)
            .map(|used| used.len())
            .map_err(Into::into)
    }

    fn deserialize_from(buffer: &[u8]) -> Result<(Self, usize), SerializationError> {
        let (key, rest): (Self, &[u8]) = postcard::take_from_bytes(buffer).map_err(SerializationError::from)?;
        Ok((key, buffer.len() - rest.len()))
    }

    fn get_len(buffer: &[u8]) -> Result<usize, SerializationError> {
        Self::deserialize_from(buffer).map(|(_, len)| len)
    }
}

/// Fixed-size, serde-friendly form of a CTAP credential.
///
/// All strings and byte strings are copied out of the shared CTAP request
/// buffer. No private key material is present.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct StoredCredential {
    id: heapless::Vec<u8, 64>,
    rp_id: heapless::String<64>,
    rp_name: Option<heapless::String<64>>,
    user_id: heapless::Vec<u8, 64>,
    user_name: Option<heapless::String<64>>,
    user_display_name: Option<heapless::String<64>>,
    key_handle: heapless::Vec<u8, 64>,
    public_key: heapless::Vec<u8, 65>,
    discoverable: bool,
    created: u64,
    uv_policy: u8,
}

impl StoredCredential {
    fn from_credential(cred: &Credential) -> Result<Self, StoreError> {
        fn bytes(src: &[u8]) -> Result<heapless::Vec<u8, 64>, StoreError> {
            heapless::Vec::from_slice(src).map_err(|_| StoreError::Full)
        }
        fn text(src: &Option<Text>) -> Result<Option<heapless::String<64>>, StoreError> {
            src.as_ref()
                .map(|t| heapless::String::try_from(t.as_str()).map_err(|_| StoreError::Full))
                .transpose()
        }

        Ok(Self {
            id: bytes(&cred.id)?,
            rp_id: heapless::String::try_from(cred.rp_id.as_str()).map_err(|_| StoreError::Full)?,
            rp_name: text(&cred.rp_name)?,
            user_id: bytes(&cred.user_id)?,
            user_name: text(&cred.user_name)?,
            user_display_name: text(&cred.user_display_name)?,
            key_handle: bytes(&cred.key_handle)?,
            public_key: heapless::Vec::from_slice(&cred.public_key).map_err(|_| StoreError::Full)?,
            discoverable: cred.discoverable,
            created: cred.created,
            uv_policy: cred.uv_policy as u8,
        })
    }

    fn into_credential(self) -> Credential {
        fn bytes<const N: usize>(src: heapless::Vec<u8, N>) -> Bytes {
            Bytes::copy_from_slice(&src)
        }
        fn text(src: Option<heapless::String<64>>) -> Option<Text> {
            src.and_then(|s| Text::new(Bytes::copy_from_slice(s.as_bytes())))
        }

        Credential {
            id: bytes(self.id),
            rp_id: Text::new(Bytes::copy_from_slice(self.rp_id.as_bytes())).unwrap_or_else(|| Text::from("")),
            rp_name: text(self.rp_name),
            user_id: bytes(self.user_id),
            user_name: text(self.user_name),
            user_display_name: text(self.user_display_name),
            key_handle: bytes(self.key_handle),
            public_key: bytes(self.public_key),
            discoverable: self.discoverable,
            created: self.created,
            uv_policy: UvPolicy::from_u8(self.uv_policy).unwrap_or(UvPolicy::None),
        }
    }
}

/// Values stored in the FIDO flash map. Credentials stay inline because the
/// flash buffer is already bounded and boxing would add a heap allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum FidoValue {
    Credential(StoredCredential),
    SignCount(u32),
    RandomCounter(u64),
}

impl<'a> PostcardValue<'a> for FidoValue {}

fn map_err<F: AsyncNorFlash>(e: SSError<F::Error>) -> StoreError {
    let _ = e;
    StoreError::Io(String::from("FIDO flash I/O error"))
}

struct StoreInner<F: AsyncMultiwriteNorFlash> {
    map: MapStorage<FidoKey, F, FidoCache>,
    buffer: [u8; BUFFER_SIZE],
}

impl<F: AsyncMultiwriteNorFlash> StoreInner<F> {
    fn new(flash: F, range: Range<u32>) -> Self {
        let page_count = ((range.end - range.start) / F::ERASE_SIZE as u32) as usize;
        let inner = Self {
            map: MapStorage::new(
                flash,
                MapConfig::new(range),
                Cache::new(
                    CalculatedPageStates::new(page_count),
                    ArrayPagePointers::new(),
                    ArrayKeyPointers::new(),
                ),
            ),
            buffer: [0; BUFFER_SIZE],
        };
        inner
    }

    /// A blank partition has no valid cache; format it and write the counters.
    async fn ensure_initialized(&mut self) {
        let Self { map, buffer } = self;
        let initialized = matches!(
            map.fetch_item::<FidoValue>(&mut buffer[..], &FidoKey::SignCount).await,
            Ok(Some(FidoValue::SignCount(_)))
        );
        if initialized {
            return;
        }
        let _ = map.erase_all().await;
        let _ = map
            .store_item(&mut buffer[..], &FidoKey::SignCount, &FidoValue::SignCount(0))
            .await;
        let _ = map
            .store_item(&mut buffer[..], &FidoKey::RandomCounter, &FidoValue::RandomCounter(0))
            .await;
    }

    async fn credential(&mut self, slot: u16) -> Result<Option<Arc<Credential>>, StoreError> {
        let Self { map, buffer } = self;
        match map
            .fetch_item::<FidoValue>(&mut buffer[..], &FidoKey::Credential(slot))
            .await
            .map_err(map_err::<F>)?
        {
            Some(FidoValue::Credential(cred)) => Ok(Some(Arc::new(cred.into_credential()))),
            _ => Ok(None),
        }
    }
}

/// Handle to the FIDO credential store.
///
/// `Rc<RefCell<..>>` lets the synchronous and async CTAP APIs share one store
/// from the single FIDO task. Flash mutexes are acquired per operation.
pub struct FidoStore<'a, F: AsyncMultiwriteNorFlash + 'a> {
    inner: Rc<RefCell<StoreInner<F>>>,
    _lifetime: core::marker::PhantomData<&'a ()>,
}

impl<'a, F: AsyncMultiwriteNorFlash + 'a> Clone for FidoStore<'a, F> {
    fn clone(&self) -> Self {
        Self {
            inner: Rc::clone(&self.inner),
            _lifetime: core::marker::PhantomData,
        }
    }
}

impl<'a, F: AsyncMultiwriteNorFlash + 'a> FidoStore<'a, F> {
    /// Create a store over an async flash view.
    pub fn new(flash: F, range: Range<u32>) -> Self {
        let store = Self::new_uninitialized(flash, range);
        block_on(store.ensure_initialized());
        store
    }

    pub(crate) fn new_uninitialized(flash: F, range: Range<u32>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(StoreInner::new(flash, range))),
            _lifetime: core::marker::PhantomData,
        }
    }

    async fn ensure_initialized(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.ensure_initialized().await;
    }

    /// Consume one value of the boot-unique random counter.
    ///
    /// The counter is persisted before it is returned, so an HMAC-derived
    /// credential id is never reused after a reboot.
    pub(crate) fn next_random_counter(&self) -> Result<u64, StoreError> {
        block_on(self.next_random_counter_async())
    }

    pub(crate) async fn next_random_counter_async(&self) -> Result<u64, StoreError> {
        let mut inner = self.inner.borrow_mut();
        let StoreInner { map, buffer } = &mut *inner;
        let current = match map
            .fetch_item::<FidoValue>(&mut buffer[..], &FidoKey::RandomCounter)
            .await
            .map_err(map_err::<F>)?
        {
            Some(FidoValue::RandomCounter(n)) => n,
            _ => 0,
        };
        let next = current.checked_add(1).ok_or(StoreError::CounterExhausted)?;
        map.store_item(
            &mut buffer[..],
            &FidoKey::RandomCounter,
            &FidoValue::RandomCounter(next),
        )
        .await
        .map_err(map_err::<F>)?;
        Ok(next)
    }

    async fn credential_async(&self, slot: u16) -> Result<Option<Arc<Credential>>, StoreError> {
        let mut inner = self.inner.borrow_mut();
        inner.credential(slot).await
    }

    async fn get_async(&self, id: &[u8]) -> Result<Option<Arc<Credential>>, StoreError> {
        for slot in 0..MAX_CREDENTIALS {
            if let Some(cred) = self.credential_async(slot).await?
                && cred.id.as_slice() == id
            {
                return Ok(Some(cred));
            }
        }
        Ok(None)
    }

    async fn list_rp_async(&self, rp_id: &str) -> Result<Vec<Arc<Credential>>, StoreError> {
        let mut inner = self.inner.borrow_mut();
        let StoreInner { map, buffer } = &mut *inner;
        let mut iter = map.fetch_all_items(&mut buffer[..]).await.map_err(map_err::<F>)?;
        let mut found: Vec<Arc<Credential>> = Vec::new();
        while let Some((_, value)) = iter.next::<FidoValue>(&mut buffer[..]).await.map_err(map_err::<F>)? {
            let FidoValue::Credential(stored) = value else { continue };
            let cred = stored.into_credential();
            if cred.rp_id.as_str() != rp_id {
                continue;
            }
            match found.iter().position(|c| c.id == cred.id) {
                Some(idx) => found[idx] = Arc::new(cred),
                None => found.push(Arc::new(cred)),
            }
        }
        Ok(found)
    }

    async fn insert_async(&self, cred: Arc<Credential>) -> Result<(), StoreError> {
        let mut inner = self.inner.borrow_mut();
        let mut free = None;
        for slot in 0..MAX_CREDENTIALS {
            match inner.credential(slot).await? {
                Some(existing) if existing.id == cred.id => {
                    let StoreInner { map, buffer } = &mut *inner;
                    let stored = StoredCredential::from_credential(&cred)?;
                    return map
                        .store_item(
                            &mut buffer[..],
                            &FidoKey::Credential(slot),
                            &FidoValue::Credential(stored),
                        )
                        .await
                        .map_err(map_err::<F>);
                }
                Some(_) => {}
                None => {
                    if free.is_none() {
                        free = Some(slot);
                    }
                }
            }
        }
        let slot = free.ok_or(StoreError::Full)?;
        let StoreInner { map, buffer } = &mut *inner;
        let stored = StoredCredential::from_credential(&cred)?;
        map.store_item(
            &mut buffer[..],
            &FidoKey::Credential(slot),
            &FidoValue::Credential(stored),
        )
        .await
        .map_err(map_err::<F>)
    }

    async fn remove_async(&self, id: &[u8]) -> Result<Option<Arc<Credential>>, StoreError> {
        let mut inner = self.inner.borrow_mut();
        for slot in 0..MAX_CREDENTIALS {
            let Some(cred) = inner.credential(slot).await? else {
                continue;
            };
            if cred.id.as_slice() != id {
                continue;
            }
            let StoreInner { map, buffer } = &mut *inner;
            map.remove_item(&mut buffer[..], &FidoKey::Credential(slot))
                .await
                .map_err(map_err::<F>)?;
            return Ok(Some(cred));
        }
        Ok(None)
    }

    async fn clear_async(&self) -> Result<Vec<Arc<Credential>>, StoreError> {
        let mut inner = self.inner.borrow_mut();
        let mut removed = Vec::new();
        for slot in 0..MAX_CREDENTIALS {
            let Some(cred) = inner.credential(slot).await? else {
                continue;
            };
            let StoreInner { map, buffer } = &mut *inner;
            map.remove_item(&mut buffer[..], &FidoKey::Credential(slot))
                .await
                .map_err(map_err::<F>)?;
            removed.push(cred);
        }
        Ok(removed)
    }

    async fn next_sign_count_async(&self) -> Result<u32, StoreError> {
        let mut inner = self.inner.borrow_mut();
        let StoreInner { map, buffer } = &mut *inner;
        let current = match map
            .fetch_item::<FidoValue>(&mut buffer[..], &FidoKey::SignCount)
            .await
            .map_err(map_err::<F>)?
        {
            Some(FidoValue::SignCount(n)) => n,
            _ => 0,
        };
        let next = current.checked_add(1).ok_or(StoreError::CounterExhausted)?;
        map.store_item(&mut buffer[..], &FidoKey::SignCount, &FidoValue::SignCount(next))
            .await
            .map_err(map_err::<F>)?;
        Ok(next)
    }
}

impl<F: AsyncMultiwriteNorFlash> CredentialStore for FidoStore<'_, F> {
    fn get(&self, id: &[u8]) -> Result<Option<Arc<Credential>>, StoreError> {
        block_on(self.get_async(id))
    }

    fn list_rp(&self, rp_id: &str) -> Result<Vec<Arc<Credential>>, StoreError> {
        block_on(self.list_rp_async(rp_id))
    }

    fn insert(&mut self, cred: Arc<Credential>) -> Result<(), StoreError> {
        block_on(self.insert_async(cred))
    }

    fn remove(&mut self, id: &[u8]) -> Result<Option<Arc<Credential>>, StoreError> {
        block_on(self.remove_async(id))
    }

    fn clear(&mut self) -> Result<Vec<Arc<Credential>>, StoreError> {
        block_on(self.clear_async())
    }

    fn next_sign_count(&mut self) -> Result<u32, StoreError> {
        block_on(self.next_sign_count_async())
    }
}

/// Adapter for `AsyncAuthenticator` without blocking inside a CTAP operation.
pub struct AsyncFidoStore<'a, F: AsyncMultiwriteNorFlash + 'a> {
    inner: FidoStore<'a, F>,
}

impl<'a, F: AsyncMultiwriteNorFlash + 'a> Clone for AsyncFidoStore<'a, F> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, F: AsyncMultiwriteNorFlash + 'a> AsyncFidoStore<'a, F> {
    pub(crate) fn new(inner: FidoStore<'a, F>) -> Self {
        Self { inner }
    }

    pub(crate) async fn ensure_initialized(&self) {
        self.inner.ensure_initialized().await;
    }

    pub(crate) async fn next_random_counter(&self) -> Result<u64, StoreError> {
        self.inner.next_random_counter_async().await
    }
}

impl<F: AsyncMultiwriteNorFlash> AsyncCredentialStore for AsyncFidoStore<'_, F> {
    async fn get(&self, id: &[u8]) -> Result<Option<Arc<Credential>>, StoreError> {
        self.inner.get_async(id).await
    }

    async fn list_rp(&self, rp_id: &str) -> Result<Vec<Arc<Credential>>, StoreError> {
        self.inner.list_rp_async(rp_id).await
    }

    async fn insert(&mut self, cred: Arc<Credential>) -> Result<(), StoreError> {
        self.inner.insert_async(cred).await
    }

    async fn remove(&mut self, id: &[u8]) -> Result<Option<Arc<Credential>>, StoreError> {
        self.inner.remove_async(id).await
    }

    async fn clear(&mut self) -> Result<Vec<Arc<Credential>>, StoreError> {
        self.inner.clear_async().await
    }

    async fn next_sign_count(&mut self) -> Result<u32, StoreError> {
        self.inner.next_sign_count_async().await
    }
}

/// Convenience constructor for firmware code using an async flash view.
pub fn new_store<'a, F: AsyncMultiwriteNorFlash + 'a>(flash: F, range: Range<u32>) -> FidoStore<'a, F> {
    FidoStore::new(flash, range)
}
