//! `pointFromRegs` (polling.js, seit 8c0f34ea = `decodePointRegs`) und `decodeSunspecFloat32` (services/inverter/sunspec.js).

use dvhub_config::profile::PointConf;

/// SunSpec-Float32 aus zwei Registern; `None` für NaN/±Inf (SunSpec „not implemented“).
pub fn decode_float32(regs: &[u16], word_order: Option<&str>) -> Option<f64> {
    if regs.len() < 2 {
        return None;
    }
    let le = word_order.unwrap_or("be").to_ascii_lowercase().starts_with('l');
    let (hi, lo) = if le { (regs[1], regs[0]) } else { (regs[0], regs[1]) };
    let v = f32::from_bits((u32::from(hi) << 16) | u32::from(lo));
    v.is_finite().then_some(f64::from(v))
}

/// Registerwörter → Ingenieurwert für einen typisierten Punkt (`pointFromRegs` = `decodePointRegs` in
/// `point-read.js`). Die Regeln stehen in [`crate::point_read::decode_point_regs`]; hier nur die Brücke vom
/// typisierten [`PointConf`] (z. B. Rücklesung im Schreibtor). Der Poller dekodiert mit der Config des Plans.
pub fn point_from_regs(regs: &[u16], conf: &PointConf) -> Option<f64> {
    let serde_json::Value::Object(c) = serde_json::to_value(conf).ok()? else { return None };
    crate::point_read::decode_point_regs(regs, &c, false, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conf(json: &str) -> PointConf {
        serde_json::from_str(json).expect("conf")
    }

    #[test]
    fn victron_punkte_wie_node() {
        // Erwartungswerte mit polling.js pointFromRegs (Node 26) gegengerechnet, siehe
        // tests/node_vectors.rs für die vollständige Vektorliste.
        let soc = conf(r#"{"enabled":true,"fc":4,"address":843,"quantity":1,"signed":false,"scale":1,"offset":0}"#);
        assert_eq!(point_from_regs(&[57], &soc), Some(57.0));
        let bat = conf(r#"{"enabled":true,"fc":4,"address":842,"quantity":1,"signed":true,"scale":1,"offset":0}"#);
        assert_eq!(point_from_regs(&[0xfc18], &bat), Some(-1000.0));
        let sp = conf(
            r#"{"enabled":true,"fc":3,"address":2716,"quantity":2,"signed":true,"scale":1,"offset":0,"readType":"int32","wordOrder":"be"}"#,
        );
        assert_eq!(point_from_regs(&[0xffff, 0xffd8], &sp), Some(-40.0));
        assert_eq!(point_from_regs(&[0x0001, 0x0000], &sp), Some(65536.0));
        let minsoc = conf(r#"{"enabled":true,"fc":4,"address":2901,"quantity":1,"signed":false,"scale":0.1,"offset":0}"#);
        assert_eq!(point_from_regs(&[105], &minsoc), Some(10.5));
        let md = conf(
            r#"{"enabled":true,"fc":4,"address":2704,"quantity":1,"signed":true,"scale":10,"offset":0,"rawSentinels":[-1,0],"rawSentinelMap":{"-1":32767}}"#,
        );
        assert_eq!(point_from_regs(&[0xffff], &md), Some(-1.0), "Sentinel -1 unskaliert");
        assert_eq!(point_from_regs(&[0], &md), Some(0.0));
        assert_eq!(point_from_regs(&[32767], &md), Some(-1.0), "32767 = unbegrenzt");
        assert_eq!(point_from_regs(&[2400], &md), Some(24000.0));
        let sc = conf(r#"{"enabled":true,"fc":4,"address":817,"quantity":3,"signed":false,"scale":1,"offset":0,"sumRegisters":true}"#);
        assert_eq!(point_from_regs(&[100, 200, 300], &sc), Some(600.0));
        assert_eq!(point_from_regs(&[], &sc), None);
    }

    #[test]
    fn float32_mit_sentinel() {
        assert_eq!(decode_float32(&[0x3fc0, 0x0000], None), Some(1.5));
        assert_eq!(decode_float32(&[0x7fc0, 0x0000], None), None, "NaN = not implemented");
        assert_eq!(decode_float32(&[0x0000, 0xc2c8], Some("le")), Some(-100.0));
    }
}
