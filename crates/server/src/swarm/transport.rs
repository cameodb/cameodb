//! The port the cluster's connections are made from.

use std::pin::Pin;
use std::task::{Context, Poll};

use libp2p::Multiaddr;
use libp2p::core::transport::{
    DialOpts, ListenerId, PortUse, Transport, TransportError, TransportEvent,
};

/// `T`, with every dial made from a port of its own.
///
/// libp2p dials from the port it listens on, which is of use only behind a NAT. Two nodes that dial
/// each other at the same moment then use the same pair of addresses, and TCP makes one connection
/// of the two dials, on which both ends are the caller: the handshake fails on both. While the
/// system holds the pair, macOS also refuses each redial over it with "address already in use".
/// Set here and not dial by dial, since Kademlia and the actors' registry dial as well.
pub(super) struct FromNewPort<T>(pub(super) T);

impl<T: Transport + Unpin> Transport for FromNewPort<T> {
    type Output = T::Output;
    type Error = T::Error;
    type ListenerUpgrade = T::ListenerUpgrade;
    type Dial = T::Dial;

    fn listen_on(
        &mut self,
        id: ListenerId,
        addr: Multiaddr,
    ) -> Result<(), TransportError<Self::Error>> {
        self.0.listen_on(id, addr)
    }

    fn remove_listener(&mut self, id: ListenerId) -> bool {
        self.0.remove_listener(id)
    }

    fn dial(
        &mut self,
        addr: Multiaddr,
        opts: DialOpts,
    ) -> Result<Self::Dial, TransportError<Self::Error>> {
        let port_use = PortUse::New;
        self.0.dial(addr, DialOpts { port_use, ..opts })
    }

    fn poll(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<TransportEvent<Self::ListenerUpgrade, Self::Error>> {
        Pin::new(&mut self.get_mut().0).poll(cx)
    }
}
