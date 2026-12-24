// SPDX-License-Identifier: AGPL-3.0-only

//! The socket the peers talk over.
//!
//! The design's Phase 5 says the multi-machine exchange is "opt-in, LAN",
//! and that "any external call ... requires an interactive
//! `rgy --allow-network …` / config flag with a printed scope;
//! deny-by-default, never implied by a search query".
//!
//! So this module is deliberately **dumb**: it moves bytes and it does not
//! decide whether they may be moved. The consent belongs to the command
//! that calls it, and the SECRET belongs to the bundle — which is sealed
//! before it is sent and opened after it arrives.
//!
//! That is the whole authentication story, and it is a good one: a peer
//! that does not hold the shared secret gets a blob it cannot open, and
//! the plaintext of the documents never leaves the machine that has them.
//! There is no password to send and no session to establish.
//!
//! The wire format is a length and the bytes: four bytes, little-endian,
//! then the bundle. The length is CAPED, so a peer that claims a size the
//! reader cannot hold is refused before anything is allocated for it.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};

/// The largest bundle a reader will take.
///
/// The cap is what stands between a hostile peer and an allocation the
/// reader did not ask for.
pub const MAX_BUNDLE: usize = 1 << 30;

/// The default address a peer listens on.
///
/// The loopback address, because a peer that answers on every interface
/// is a peer that answers to the whole network, and the consent says
/// "LAN" without saying "the internet".
pub const DEFAULT_ADDRESS: &str = "127.0.0.1:8733";

/// The address a peer listens on, as the reader wrote it.
pub fn default_address() -> String {
    String::from(DEFAULT_ADDRESS)
}

/// The socket's address, resolved.
fn resolve(address: &str) -> io::Result<SocketAddr> {
    address
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the address names nothing"))
}

/// Serve the bundles to peers, for as long as the program runs.
///
/// The bundle is built AGAIN for each peer, so a peer that arrives after
/// the index has moved on gets the index as it is now and not the one it
/// was when the service started. A snapshot that goes stale quietly is
/// worse than no service.
///
/// The listener is bound once, so the port never changes under a peer that
/// was told where to come.
pub fn serve_bundles(
    address: &str,
    mut build: impl FnMut() -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    let listener = TcpListener::bind(resolve(address)?)?;
    let local = listener.local_addr()?;
    // The port is on the standard error: the bundle itself is the answer
    // and the address is the news.
    eprintln!("rgy: serving on {local}");
    for peer in listener.incoming() {
        let mut stream = match peer {
            Ok(stream) => stream,
            Err(why) => {
                eprintln!("rgy: a peer could not be accepted: {why}");
                continue;
            }
        };
        let bundle = match build() {
            Ok(bundle) => bundle,
            Err(why) => {
                eprintln!("rgy: the bundle could not be built: {why}");
                continue;
            }
        };
        if let Err(why) = write_bundle(&mut stream, &bundle) {
            eprintln!("rgy: the bundle could not be sent: {why}");
        }
    }
    Ok(())
}

/// Fetch a bundle from a peer.
pub fn fetch_bundle(address: &str) -> io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect(resolve(address)?)?;
    read_bundle(&mut stream)
}

/// The bundle, written to a stream.
///
/// The socket is DRAINED before it is closed, and the drain is BOUNDED.
///
/// Closing a socket with unread data in it makes the platform send a
/// RESET, and a reset discards what the peer had not read yet -- so a peer
/// that was a moment behind would lose the bundle and see the connection
/// broken instead of the answer. Draining makes the answer arrive; the
/// bound keeps a peer that never closes from holding the writer for ever.
fn write_bundle(stream: &mut TcpStream, bundle: &[u8]) -> io::Result<()> {
    let length = u32::try_from(bundle.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the bundle is too large to send",
        )
    })?;
    stream.write_all(&length.to_le_bytes())?;
    stream.write_all(bundle)?;
    stream.flush()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut sink = [0u8; 1024];
    while let Ok(n) = stream.read(&mut sink) {
        if n == 0 {
            break;
        }
    }
    Ok(())
}

/// The bundle, read from a stream.
fn read_bundle(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_BUNDLE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the peer claims a bundle larger than this reader takes",
        ));
    }
    let mut bundle = vec![0u8; length];
    stream.read_exact(&mut bundle)?;
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_travels_from_one_side_to_the_other() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("the listener binds");
        let address = listener.local_addr().expect("the address is there");
        let payload = b"the sealed bundle".to_vec();
        let sent = payload.clone();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a peer connects");
            write_bundle(&mut stream, &sent).expect("the bundle is written");
        });

        let mut stream = TcpStream::connect(address).expect("the client connects");
        let received = read_bundle(&mut stream).expect("the bundle is read");
        // The client closes its side, so the server's drain sees the end.
        drop(stream);
        server.join().expect("the server finishes");

        assert_eq!(received, payload);
    }

    /// A peer that claims a size the reader cannot hold is refused BEFORE
    /// anything is allocated for it.
    #[test]
    fn a_lying_length_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("the listener binds");
        let address = listener.local_addr().expect("the address is there");

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a peer connects");
            let lie = (MAX_BUNDLE as u32) + 1;
            stream
                .write_all(&lie.to_le_bytes())
                .expect("the lie is written");
        });

        let mut stream = TcpStream::connect(address).expect("the client connects");
        let answer = read_bundle(&mut stream);
        server.join().expect("the server finishes");

        assert!(answer.is_err(), "the lie must be refused");
    }

    /// An empty bundle is a bundle.
    #[test]
    fn an_empty_bundle_travels() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("the listener binds");
        let address = listener.local_addr().expect("the address is there");

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a peer connects");
            write_bundle(&mut stream, &[]).expect("the bundle is written");
        });

        let mut stream = TcpStream::connect(address).expect("the client connects");
        let received = read_bundle(&mut stream).expect("the bundle is read");
        // The client closes its side, so the server's drain sees the end.
        drop(stream);
        server.join().expect("the server finishes");

        assert!(received.is_empty());
    }

    /// The default address is the loopback one.
    #[test]
    fn the_default_address_is_the_loopback_one() {
        assert!(default_address().starts_with("127.0.0.1:"));
    }
}
