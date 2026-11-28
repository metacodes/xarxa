//! Optional ingress indexes. The slab owns sockets and defines iteration order.
use alloc::vec::Vec;
use core::hash::Hash;
use core::ops::{Deref, DerefMut};

use hashbrown::HashMap;

use super::Slab;
use crate::iface::IfaceHandle;
use crate::wire::IpAddr;

pub(crate) trait Indexed {
    type Key: Copy + Eq + Hash;
    fn key(&self) -> Option<Self::Key>;
    // ICMP quotes carry a flow tuple but do not identify its outgoing interface.
    fn unscoped(_key: Self::Key) -> Option<Self::Key> {
        None
    }
}

pub(crate) struct SocketSlab<T: Indexed, const N: usize> {
    sockets: Slab<T, N>,
    index: SocketIndex<T::Key>,
}

struct SocketIndex<K> {
    by_key: HashMap<K, Bucket>,
    keys: Vec<Option<K>>,
}

// Most bindings select exactly one socket. Keep that slot in the hash table
// itself. Only a collision (for example, two interface-specific ICMP flows)
// needs a separate allocation.
enum Bucket {
    One(usize),
    Many(Vec<usize>),
}

impl Bucket {
    fn indices(&self) -> &[usize] {
        match self {
            Self::One(i) => core::slice::from_ref(i),
            Self::Many(indices) => indices,
        }
    }

    fn insert(&mut self, i: usize) {
        match self {
            Self::One(first) => *self = Self::Many(alloc::vec![i.min(*first), i.max(*first)]),
            Self::Many(indices) => indices.insert(indices.partition_point(|&slot| slot < i), i),
        }
    }

    /// Whether the bucket is now empty.
    fn remove(&mut self, i: usize) -> bool {
        let Self::Many(indices) = self else { return true };
        indices.remove(indices.binary_search(&i).unwrap());
        if indices.len() == 1 {
            *self = Self::One(indices[0]);
        }
        false
    }
}

/// The part of the index a socket view can change.
pub(crate) struct IndexEntry<'a, K> {
    index: &'a mut SocketIndex<K>,
    slot: usize,
    unscoped: fn(K) -> Option<K>,
}

impl<K: Copy + Eq + Hash> IndexEntry<'_, K> {
    pub fn set(&mut self, key: Option<K>) {
        let old = &mut self.index.keys[self.slot];
        if *old == key {
            return;
        }
        for old_key in old
            .take()
            .into_iter()
            .flat_map(|k| [Some(k), (self.unscoped)(k)].into_iter().flatten())
        {
            let indices = self.index.by_key.get_mut(&old_key).unwrap();
            if indices.remove(self.slot) {
                self.index.by_key.remove(&old_key);
            }
        }
        for key in key
            .into_iter()
            .flat_map(|k| [Some(k), (self.unscoped)(k)].into_iter().flatten())
        {
            self.index
                .by_key
                .entry(key)
                .and_modify(|bucket| bucket.insert(self.slot))
                .or_insert(Bucket::One(self.slot));
        }
        *old = key;
    }
}

impl<T: Indexed, const N: usize> SocketSlab<T, N> {
    pub fn new() -> Self {
        Self {
            sockets: Slab::new(),
            index: SocketIndex {
                by_key: HashMap::new(),
                keys: Vec::new(),
            },
        }
    }

    pub fn add_with(&mut self, f: impl FnOnce(usize) -> T) -> Result<usize, crate::error::Full> {
        let slot = self.sockets.add_with(f)?;
        if slot == self.index.keys.len() {
            self.index.keys.push(None);
        }
        self.refresh(slot);
        Ok(slot)
    }

    pub fn remove(&mut self, slot: usize) {
        self.entry(slot).0.set(None);
        self.sockets.remove(slot);
    }

    #[cfg(test)]
    pub fn take(&mut self, slot: usize) -> T {
        self.entry(slot).0.set(None);
        self.sockets.take(slot)
    }

    pub fn entry(&mut self, slot: usize) -> (IndexEntry<'_, T::Key>, &mut T) {
        (
            IndexEntry {
                index: &mut self.index,
                slot,
                unscoped: T::unscoped,
            },
            self.sockets.get_mut(slot),
        )
    }

    pub fn refresh(&mut self, slot: usize) {
        let (mut entry, socket) = self.entry(slot);
        entry.set(socket.key());
    }

    pub fn contains_other(&self, key: T::Key, slot: usize) -> bool {
        self.index.by_key.get(&key).is_some_and(|bucket| {
            bucket
                .indices()
                .iter()
                .any(|&i| i != slot && self.sockets.get(i).key() == Some(key))
        })
    }

    pub fn visit_mut(&mut self, mut f: impl FnMut(&mut T)) {
        for (slot, socket) in self.sockets.iter_mut() {
            f(socket);
            IndexEntry {
                index: &mut self.index,
                slot,
                unscoped: T::unscoped,
            }
            .set(socket.key());
        }
    }

    pub fn best(&self, keys: impl IntoIterator<Item = T::Key>, score: impl Fn(&T) -> Option<u8>) -> Option<usize> {
        let map = &self.index.by_key;
        let mut best = None;
        for key in keys {
            if let Some(indices) = map.get(&key) {
                // Slab order breaks ties within each binding and across bindings.
                if let Some((priority, index)) = indices
                    .indices()
                    .iter()
                    .find_map(|&i| score(self.sockets.get(i)).map(|priority| (priority, core::cmp::Reverse(i))))
                {
                    best = best.max(Some((priority, index)));
                }
            }
        }
        best.map(|(_, i)| i.0)
    }
}

impl<T: Indexed, const N: usize> Deref for SocketSlab<T, N> {
    type Target = Slab<T, N>;
    fn deref(&self) -> &Self::Target {
        &self.sockets
    }
}

impl<T: Indexed, const N: usize> DerefMut for SocketSlab<T, N> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sockets
    }
}

pub(crate) fn bindings(iface: IfaceHandle) -> impl Iterator<Item = Option<IfaceHandle>> {
    #[cfg(feature = "iface-bind")]
    {
        [Some(iface), None].into_iter()
    }
    #[cfg(not(feature = "iface-bind"))]
    {
        let _ = iface;
        [None].into_iter()
    }
}

/// Binding to use when dispatching ordinary packets or quoted ICMP flows.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FlowScope {
    Bound(Option<IfaceHandle>),
    #[cfg(all(feature = "iface-bind", feature = "icmp-errors"))]
    All,
}

pub(crate) fn flow_scopes(arrival: Option<IfaceHandle>) -> impl Iterator<Item = FlowScope> {
    let second = match arrival {
        Some(i) if cfg!(feature = "iface-bind") => Some(FlowScope::Bound(Some(i))),
        #[cfg(all(feature = "iface-bind", feature = "icmp-errors"))]
        None => Some(FlowScope::All),
        _ => None,
    };
    [Some(FlowScope::Bound(None)), second].into_iter().flatten()
}

pub(crate) fn addresses(addr: IpAddr) -> [Option<IpAddr>; 3] {
    let wildcard = match addr {
        #[cfg(feature = "ipv4")]
        IpAddr::V4(_) => IpAddr::V4(core::net::Ipv4Addr::UNSPECIFIED),
        #[cfg(feature = "ipv6")]
        IpAddr::V6(_) => IpAddr::V6(core::net::Ipv6Addr::UNSPECIFIED),
    };
    [Some(addr), Some(wildcard), None]
}
