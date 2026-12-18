//! Adapter-Schnittstelle der Brücke: liegt im Kern (`dvhub_core::ports::charger`), damit `dvhub-devices`
//! seine Treiber über `ctx.ports.charger_adapters` einsetzen kann, ohne an `dvhub-ev` zu hängen. Pfade hier bleiben.

pub use dvhub_core::ports::charger::{AdapterCaps, ChargeOpts, ChargerAdapter, LimitOpts, ModeHook, Proceed, StopOpts};
