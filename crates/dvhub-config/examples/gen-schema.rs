//! Schreibt `schema/hersteller.schema.json` aus den Profil-Typen.
fn main() -> std::io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("schema");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("hersteller.schema.json"), dvhub_config::profile::json_schema())
}
