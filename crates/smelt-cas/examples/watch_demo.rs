//! `smelt watch` demo: register a hot file, observe a save bump the
//! generation, stamp a certificate, and run the no-op path.
//!
//! Mirrors §2.1 "Watcher + generation certificate" and §1.4 `smelt watch`: a
//! watcher increments an in-RAM generation per close-write, a certificate
//! records `(generation, read-list)`, and the no-op path is one integer
//! compare plus one CAS probe.

use std::fs;
use std::time::Duration;

use smelt_cas::{Certificate, Key, MemoryStore, Store, Tag, Watcher, no_op};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-cas-watch-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let hot = dir.join("lib.rs");
    fs::write(&hot, b"fn a() {}\n")?;

    let mut watcher = Watcher::new()?;
    watcher.add(&hot)?;
    println!("watcher: generation = {}", watcher.generation());

    // Stamp a certificate at the current (zero) generation.
    let read_list = Key::domain("smelt watch demo", &[b"readlist"]);
    let cert = Certificate::new(watcher.generation(), read_list);
    let cert_key = cert.key();
    let mut store = MemoryStore::new();
    store.insert(cert_key, Tag::Certificate.pack(false), &cert.encode())?;
    store.commit()?;
    println!(
        "stamped certificate generation {} under key {}",
        cert.generation(),
        cert_key
    );

    // No-op path: the watcher matches the certificate ⇒ no rebuild.
    println!("no-op before edit: {}", no_op(&watcher, &store, &cert_key)?);

    // Save the file ⇒ generation++ ⇒ no-op is now false.
    fs::write(&hot, b"fn a() { /* edit */ }\n")?;
    watcher.poll(Duration::from_millis(500))?;
    println!("watcher: generation = {}", watcher.generation());
    println!("no-op after edit:  {}", no_op(&watcher, &store, &cert_key)?);

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
