//! `smelt du` demo: logical vs on-disk, holes, and shared clones counted once.
//!
//! Mirrors §1.4 `smelt du [dir]`: walk a tree, query each artifact's
//! private-byte count, and report the savings split — `sparse` for logical
//! bytes with no storage behind them, `shared_extents` for storage another
//! artifact already claimed, "Counts shared clones ONCE."

use std::fs;
use std::io::{Seek, Write};

use smelt_cas::Usage;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-cas-demo-du-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;

    // Three artifacts: one 16 KiB blob, a hardlinked clone of it (one inode,
    // two paths), and a 1 MiB file with a hole and a 4 KiB tail.
    let body = vec![0x5A_u8; 16 * 1024];
    fs::write(dir.join("artifact"), &body)?;
    fs::hard_link(dir.join("artifact"), dir.join("clone"))?;
    let holed = dir.join("holed");
    let mut file = fs::File::create(&holed)?;
    file.set_len(1024 * 1024)?;
    file.seek(std::io::SeekFrom::Start(1024 * 1024))?;
    file.write_all(&[0x2B_u8; 4096])?;
    drop(file);

    let Usage {
        logical,
        on_disk,
        shared,
        file_count,
        shared_extents,
        sparse,
    } = smelt_cas::usage(&dir)?;
    println!("du {}", dir.display());
    println!("files          {file_count}");
    println!("logical        {logical}");
    println!("on-disk        {on_disk}  (physical bytes, counted once)");
    println!("shared clones  {shared_extents}  (counted once)");
    println!("sparse holes   {sparse}");
    println!("savings        {shared} = sparse {sparse} + shared extents {shared_extents}");
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
