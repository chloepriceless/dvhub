//! Sungrow „kein Messwert“ beim Zweitgerät (Abweichung A-P06-NA-1): S32 0x7FFFFFFF, U32 0xFFFFFFFF, U16 0xFFFF und
//! S16 0x7FFF (Doku V1.1.9, Kap. 1.2) sind keine Messwerte. Node `sungrow-second.js` wertet S32 0x7FFFFFFF als
//! 2 147 483 647 W; hier ungültig (`None`).
#![allow(clippy::unwrap_used)]

use dvhub_drivers::poller::RegisterSource;
use dvhub_drivers::sungrow::{SungrowSecond, decode_sungrow_info_block, wire};
use dvhub_io::modbus::ReadRequest;
use serde_json::json;
use std::collections::BTreeMap;

/// Fake-Gerät: FC 4 liefert je Draht-Adresse die vorbereiteten Wörter (sonst 0), Zustandsblock 46 Wörter.
#[derive(Clone, Default)]
struct Dev {
    words: BTreeMap<u16, Vec<u16>>,
}

impl RegisterSource for Dev {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let r = self.words.get(&req.address).cloned().unwrap_or_else(|| vec![0; usize::from(req.quantity)]);
        async move { Ok(r) }
    }
}

fn dev(bat: [u16; 2], pv: [u16; 2], state0: u16, soc: u16) -> Dev {
    let mut d = Dev::default();
    d.words.insert(wire(5214), bat.to_vec());
    d.words.insert(wire(5017), pv.to_vec());
    let mut st = vec![0u16; 46];
    st[0] = state0;
    st[23] = soc;
    d.words.insert(wire(13000), st);
    d
}

async fn tick(d: &Dev) -> dvhub_drivers::sungrow::SecondState {
    let mut s = SungrowSecond::new();
    let cfg = json!({"sungrow": {"secondInverter": {"host": "192.0.2.9"}}});
    s.tick(&cfg, d, || 1_000).await;
    s.state.clone().unwrap()
}

#[tokio::test]
async fn zweitgeraet_gueltige_werte_bleiben() {
    // Akku 1500 W Entladen: S32 = 1500 → Rust −1500 (Ladevorzeichen), PV 4000 W, SoC 55,5 %, Zustand 0x0010.
    let st = tick(&dev([1500, 0], [4000, 0], 0x10, 555)).await;
    assert_eq!((st.battery_power_w, st.pv_power_w, st.soc_pct, st.running_state), (Some(-1500.0), Some(4000.0), Some(55.5), Some(0x10)));
}

#[tokio::test]
async fn zweitgeraet_kein_messwert_ist_ungueltig() {
    // S32 Akkuleistung 0x7FFFFFFF: kein Messwert (nicht 2 147 483 647 W).
    let st = tick(&dev([0xffff, 0x7fff], [4000, 0], 0x10, 555)).await;
    assert_eq!(st.battery_power_w, None, "S32 0x7FFFFFFF");
    assert_eq!(st.pv_power_w, Some(4000.0));
    // U32 PV 0xFFFFFFFF, U16 Zustand/SoC 0xFFFF.
    let st = tick(&dev([1500, 0], [0xffff, 0xffff], 0xffff, 0xffff)).await;
    assert_eq!((st.pv_power_w, st.running_state, st.soc_pct), (None, None, None));
    assert_eq!(st.battery_power_w, Some(-1500.0));
}

#[test]
fn infoblock_s16_und_u16_kein_messwert() {
    let mut regs = vec![0u16; 46];
    regs[0] = 0xffff; // Zustand U16
    regs[25] = 0x7fff; // Akkutemperatur S16
    regs[24] = 0xffff; // SoH U16
    let b = decode_sungrow_info_block(&regs).unwrap();
    assert_eq!((b.running_state, b.battery_temp_c, b.soh_pct), (None, None, None));
    regs[25] = 0xfff6; // −10 → −1,0 °C
    assert_eq!(decode_sungrow_info_block(&regs).unwrap().battery_temp_c, Some(-1.0));
}
