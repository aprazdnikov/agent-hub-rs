//! Coordinate journal writers in the single profile owner. Never hold a mutex
//! across a service call or wait for the other actor. Each guard covers one
//! physical project and UUID, from the final cross-check through durable save.
use super::{Kind, Result, templates};
use std::{collections::BTreeSet, sync::Mutex};
type Key = (String, String);
static ACTIVE: Mutex<BTreeSet<Key>> = Mutex::new(BTreeSet::new());
pub(crate) struct Claim(Key);
impl Claim {
    pub(crate) fn acquire(project: &str, id: &str) -> Result<Self> {
        let key = (project.to_owned(), id.to_owned());
        if !ACTIVE.lock().map_err(|_| Kind::Unavailable)?.insert(key.clone()) {
            return Err(Kind::OperationConflict);
        }
        Ok(Self(key))
    }
    pub(crate) fn check_templates(&self) -> Result<()> {
        templates::check_unused(&templates::directory()?, &self.0.0, &self.0.1)
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            active.remove(&self.0);
        }
    }
}

#[test]
fn concurrent_claims_are_scoped_and_released() {
    let first = Claim::acquire("alpha", "one").unwrap();
    std::thread::spawn(|| {
        assert!(matches!(Claim::acquire("alpha", "one"), Err(Kind::OperationConflict)));
        let _other = Claim::acquire("beta", "one").unwrap();
        let _another = Claim::acquire("alpha", "two").unwrap();
    })
    .join()
    .unwrap();
    drop(first);
    assert!(Claim::acquire("alpha", "one").is_ok());
}
