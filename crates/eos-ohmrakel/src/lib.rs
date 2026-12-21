//! Nativer Port von OHMRAKEL42 (Akkudoktor-EOS d461b80d einschließlich Wärmeplanung, siehe A-P09-48; Antworten des Dienstes für die
//! DVhub-Standardwerte gegen v0.4.2, siehe A-P09-50: #1692, #1750, #1751, #1762 sind noch nicht portiert).
//! Je Python-Datei ein Modul; Namen und Rechenreihenfolge wie im Original (siehe NOTICE).
#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]
pub mod arr;
pub mod devices;
pub mod io;
pub mod kernel;
pub mod numpy;
pub mod objective;
pub mod search;
pub mod softreserve;
pub mod tailvalue;
pub mod terminalvalue;
