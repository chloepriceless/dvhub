//! Version der Box (Node `app-version.js` @84694cce, nur `version`). Die volle Fassung (`revision`,
//! `versionLabel`, Release-Manifest) hat `dvhub-api` in `dvhub_api::app_version`; eine Quelle im Kern.

use dvhub_core::Ctx;

/// `package.json`-Version im App-Ordner (`<public>/..`), sonst die Crate-Version (A10 von `dvhub-api`).
pub fn version(ctx: &Ctx) -> String {
    let pkg = ctx.paths.public_dir.parent().map(|d| d.join("package.json"));
    pkg.and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("version").and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}
