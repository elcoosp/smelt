// The §3.2 reader: it `include!`s the generated source the build script
// wrote to `OUT_DIR/gen.rs`. The driver ingests that file into the CAS and
// serves it from the VFS under `<package>/src/gen.rs`, so the reader compiles
// against the real bytes the spawned script produced — never a checkout path.
include!("gen.rs");

/// The anchor the acceptance test links against: the constant the build
/// script generated.
pub fn anchor() -> u32 {
    GENERATED
}
