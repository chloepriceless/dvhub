//! Schreibt das JSON-Schema von `dvhub.input/1` nach `crates/dvhub-record/schema/`. `dvhub.write/2` wird nicht
//! erzeugt: es ist die gemeinsame Datei `schema/dvhub.write.2.json` (Quelle für Node und Rust).
fn main() -> std::io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("schema");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("dvhub.input-1.schema.json"), dvhub_record::input::json_schema())?;
    Ok(())
}
