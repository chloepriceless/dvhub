//! Nativer Port von OHMRAKEL42 (Akkudoktor-EOS d461b80d einschließlich Wärmeplanung, siehe A-P09-48).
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
