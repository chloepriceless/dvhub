//! `milp-optimizer.js` @84694cce (optimale Block-Platzierung der Kleinen Börsenautomatik, `pickMilpPlanSync`) gehört
//! zur Börsenautomatik und ist in `dvhub-iface::milp` portiert (LP-Text Zeichen für Zeichen wie Node, exakte
//! dynamische Programmierung statt HiGHS). Der Optimierer-Lauf ruft ihn in Node nicht auf; darum steht hier
//! nichts doppelt (keine Kante zwischen Fach-Crates). Das Akku-LP des internen Planers ist ein anderes Modell
//! (stetige Variablen, SoC-Bilanz): [`crate::milp_battery_optimizer`].
