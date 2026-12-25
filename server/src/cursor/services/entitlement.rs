//! Caches a recently confirmed official Cursor Free entitlement.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use super::auth::CursorAuthToken;

const FREE_ENTITLEMENT_TTL: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Default)]
pub struct FreeEntitlementCache {
    cached: Arc<Mutex<Option<CachedFreeEntitlement>>>,
}

struct CachedFreeEntitlement {
    token_hash: [u8; 32],
    expires_at: Instant,
}

impl FreeEntitlementCache {
    pub fn is_confirmed_free(&self, auth: CursorAuthToken<'_>) -> bool {
        let Some(token_hash) = official_token_hash(auth) else {
            return false;
        };
        let now = Instant::now();
        let mut cached = self.cached.lock();
        match cached.as_ref() {
            Some(entry) if entry.expires_at > now && entry.token_hash == token_hash => true,
            Some(entry) if entry.expires_at <= now => {
                *cached = None;
                false
            }
            _ => false,
        }
    }

    pub fn observe_membership(&self, auth: CursorAuthToken<'_>, membership_type: &str) -> bool {
        let Some(token_hash) = official_token_hash(auth) else {
            return false;
        };
        let mut cached = self.cached.lock();
        if membership_type.eq_ignore_ascii_case("free") {
            *cached = Some(CachedFreeEntitlement {
                token_hash,
                expires_at: Instant::now() + FREE_ENTITLEMENT_TTL,
            });
        } else if cached
            .as_ref()
            .is_some_and(|entry| entry.token_hash == token_hash)
        {
            *cached = None;
        }
        true
    }
}

fn official_token_hash(auth: CursorAuthToken<'_>) -> Option<[u8; 32]> {
    match auth {
        CursorAuthToken::Official(token) if !token.is_empty() => {
            Some(Sha256::digest(token.as_bytes()).into())
        }
        CursorAuthToken::Local | CursorAuthToken::Anonymous | CursorAuthToken::Official(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_only_a_confirmed_free_official_token() {
        let cache = FreeEntitlementCache::default();
        let free = CursorAuthToken::Official("official-free-token");
        let other = CursorAuthToken::Official("another-token");

        assert!(cache.observe_membership(free, "free"));

        assert!(cache.is_confirmed_free(free));
        assert!(!cache.is_confirmed_free(other));
    }

    #[test]
    fn confirmed_non_free_membership_clears_the_same_token() {
        let cache = FreeEntitlementCache::default();
        let token = CursorAuthToken::Official("official-token");
        assert!(cache.observe_membership(token, "free"));

        assert!(cache.observe_membership(token, "pro"));

        assert!(!cache.is_confirmed_free(token));
    }

    #[test]
    fn local_and_anonymous_tokens_never_enter_the_entitlement_cache() {
        let cache = FreeEntitlementCache::default();

        for token in [
            CursorAuthToken::Local,
            CursorAuthToken::Anonymous,
            CursorAuthToken::Official(""),
        ] {
            assert!(!cache.observe_membership(token, "free"));
            assert!(!cache.is_confirmed_free(token));
        }
        assert!(cache.cached.lock().is_none());
    }

    #[test]
    fn expired_confirmation_is_removed() {
        let cache = FreeEntitlementCache::default();
        let token = CursorAuthToken::Official("official-token");
        let token_hash = official_token_hash(token).unwrap();
        *cache.cached.lock() = Some(CachedFreeEntitlement {
            token_hash,
            expires_at: Instant::now() - Duration::from_secs(1),
        });

        assert!(!cache.is_confirmed_free(token));
        assert!(cache.cached.lock().is_none());
    }
}
