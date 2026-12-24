//! The key under which the cache keeps what an action made.
use crate::files::Hash;

pub struct Key(Vec<Vec<u8>>);

impl Key {
    pub fn new(kind: &str) -> Key {
        Key(vec![kind.into()])
    }
    pub fn add(&mut self, part: impl ToString) {
        self.0.push(part.to_string().into_bytes());
    }
    pub fn finish(self) -> Hash {
        Hash::of(&self.0.iter().map(|p| p.as_slice()).collect::<Vec<_>>())
    }
}
