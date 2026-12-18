//! Mehrere E-Autos an EOS (Plan MEHRERE-AUTOS.md): Aufgaben für ein Auto bleiben wie bisher, mehrere Autos werden alle gemeldet.
#![allow(clippy::unwrap_used)]
use dvhub_optimizer::eos_ohmrakel::{OhmDeviceInput, build_ohm_device_tasks};
use serde_json::{Value, json};

fn battery() -> Value {
    json!({"device_id": "battery1", "capacity_wh": 77000, "max_charge_power_w": 24000, "min_soc_percentage": 5,
           "max_soc_percentage": 95, "charging_efficiency": 0.97, "discharging_efficiency": 0.97})
}

fn inverter() -> Value {
    json!({"device_id": "inverter1", "max_power_w": 24000, "max_ac_charge_power_w": 24000, "battery_id": "battery1",
           "dc_to_ac_efficiency": 0.95, "ac_to_dc_efficiency": 0.95})
}

fn car(id: &str, cap: u32, max_w: u32) -> Value {
    json!({"device_id": id, "capacity_wh": cap, "charging_efficiency": 0.88, "discharging_efficiency": 0.88,
           "max_charge_power_w": max_w, "min_charge_power_w": 50, "charge_rates": [0, 0.5, 1],
           "min_soc_percentage": 50, "max_soc_percentage": 90, "min_soc_deadline_datetime": null,
           "charge_start_datetime": null, "soc_value_steps": null})
}

fn tasks(vehicles: Option<&[Value]>) -> Vec<Value> {
    build_ohm_device_tasks(&OhmDeviceInput {
        batteries: &[battery()],
        inverters: &[inverter()],
        vehicles,
        direct_marketing: Some(&json!(true)),
        export_limit_w: 0.0,
        reserve: None,
    })["tasks"]
        .as_array()
        .unwrap()
        .clone()
}

fn section<'a>(t: &'a [Value], name: &str) -> &'a Value {
    &t.iter().find(|x| x["section"] == json!(name)).unwrap_or_else(|| panic!("{name} fehlt"))["body"]
}

#[test]
fn ein_auto_aufgaben_wie_bisher() {
    let t = tasks(Some(&[car("ev11", 60000, 11000)]));
    let sections: Vec<&str> = t.iter().map(|x| x["section"].as_str().unwrap()).collect();
    assert_eq!(
        &sections[sections.len() - 3..],
        ["profile/battery/dvhub-ev", "devices/max_electric_vehicles", "devices/electric_vehicles"],
        "Reihenfolge und Namen wie bisher"
    );
    assert_eq!(section(&t, "devices/max_electric_vehicles"), &json!(1));
    let bodies = section(&t, "devices/electric_vehicles");
    assert_eq!(bodies.as_object().unwrap().keys().collect::<Vec<_>>(), ["ev11"]);
    assert_eq!(bodies["ev11"]["battery_profile"], json!("dvhub-ev"));
    assert_eq!(
        bodies["ev11"]["profile_adjustment"],
        json!({"nominal_capacity_wh": 60000, "max_charge_power_w": 11000, "max_discharge_power_w": 11000})
    );
    assert_eq!(bodies["ev11"]["charge_rates"], json!([0, 0.5, 1]));
    assert!(t.iter().filter(|x| x["evRegister"] == json!(true)).count() == 3);
}

#[test]
fn ohne_auto_wie_bisher() {
    let t = tasks(None);
    assert_eq!(section(&t, "devices/max_electric_vehicles"), &json!(0));
    assert_eq!(section(&t, "devices/electric_vehicles"), &json!({}));
}

#[test]
fn zwei_autos_beide_an_eos() {
    let t = tasks(Some(&[car("ev11", 60000, 11000), car("ev22", 45000, 7360)]));
    assert_eq!(section(&t, "devices/max_electric_vehicles"), &json!(2));
    let bodies = section(&t, "devices/electric_vehicles");
    assert_eq!(bodies.as_object().unwrap().keys().collect::<Vec<_>>(), ["ev11", "ev22"]);
    assert_eq!(bodies["ev11"]["battery_profile"], json!("dvhub-ev"));
    assert_eq!(bodies["ev22"]["battery_profile"], json!("dvhub-ev-ev22"));
    assert_eq!(bodies["ev22"]["profile_adjustment"]["nominal_capacity_wh"], json!(45000));
    // Je Auto ein eigenes Profil mit der eigenen Leistung.
    let p12 = section(&t, "profile/battery/dvhub-ev-ev22");
    assert_eq!(p12["charge_limit_crate"]["values"][0][0], json!(7360));
    assert_eq!(section(&t, "profile/battery/dvhub-ev")["charge_limit_crate"]["values"][0][0], json!(11000));
}

#[test]
fn nur_das_zweite_auto_angemeldet() {
    // Erstes Auto nicht angesteckt: nur ev22 geht an EOS, mit eigenem Profil.
    let t = tasks(Some(&[car("ev22", 45000, 7360)]));
    assert_eq!(section(&t, "devices/max_electric_vehicles"), &json!(1));
    assert_eq!(section(&t, "devices/electric_vehicles").as_object().unwrap().keys().collect::<Vec<_>>(), ["ev22"]);
}

// ── Netzbezugsgrenze gilt für die Summe aller Autos ─────────────────────────────────────────────────────────────

mod summe {
    use dvhub_optimizer::eos_ohmrakel::{CarSlot, SlotEv, limit_ohm_slot, limit_ohm_slot_cars};
    use serde_json::{Value, json};

    fn ev<'a>(max: &'a Value, rates: &'a Value, exec: &'a dyn Fn(f64) -> f64) -> SlotEv<'a> {
        SlotEv { max_w: Some(max), exec_w: Some(exec), rates: Some(rates) }
    }

    #[test]
    fn ein_auto_wie_limit_ohm_slot() {
        let (max, rates) = (json!(10000), json!([0, 0.5, 1]));
        let exec = |r: f64| r * 10000.0;
        let e = ev(&max, &rates, &exec);
        for import in [18_000.0, 22_000.0, 28_000.0] {
            let single = limit_ohm_slot(import, 0.0, Some(1.0), Some(&e), 1.0, 20_000.0);
            let many = limit_ohm_slot_cars(import, 0.0, &[], Some(1.0), Some(&e), 1.0, 20_000.0).map(|(v, f)| {
                assert!(f.is_empty());
                v
            });
            assert_eq!(single, many, "Import {import}");
        }
    }

    #[test]
    fn zuerst_das_weitere_auto_kuerzen_dann_das_erste() {
        let (max, rates) = (json!(10000), json!([0, 0.5, 1]));
        let exec = |r: f64| r * 10000.0;
        let e = ev(&max, &rates, &exec);
        let extra = [CarSlot { factor: Some(1.0), ev: Some(e) }];
        // 3 kWh drüber: das weitere Auto geht auf die Stufe 0,5, das erste bleibt.
        let (cut, f) = limit_ohm_slot_cars(23_000.0, 0.0, &extra, Some(1.0), Some(&e), 1.0, 20_000.0).expect("kürzen");
        assert_eq!(f, vec![Some(0.5)]);
        assert_eq!(cut["evFactor"], json!(1), "erstes Auto bleibt: {cut}");
        assert_eq!(cut["evCutWh"], json!(5000));
        assert_eq!(cut["importWh"], json!(18000));
        // 8 kWh drüber: das weitere Auto hält an, das erste bleibt (Summe 10 kW + 18 kWh Rest unter der Grenze).
        let (cut, f) = limit_ohm_slot_cars(28_000.0, 0.0, &extra, Some(1.0), Some(&e), 1.0, 20_000.0).expect("kürzen");
        assert_eq!(f, vec![Some(0.0)]);
        assert_eq!(cut["evCutWh"], json!(10000));
        assert_eq!(cut["importWh"], json!(18000));
        // 15 kWh drüber: beide gekürzt, am Ende ist der Bezug unter oder bei der Grenze.
        let (cut, f) = limit_ohm_slot_cars(35_000.0, 0.0, &extra, Some(1.0), Some(&e), 1.0, 20_000.0).expect("kürzen");
        assert_eq!(f, vec![Some(0.0)]);
        assert_eq!(cut["evFactor"], json!(0.5), "erstes Auto auf Stufe 0,5: {cut}");
        assert!(cut["importWh"].as_f64().unwrap() <= 20_000.0, "{cut}");
        // Unter der Grenze: nichts.
        assert!(limit_ohm_slot_cars(19_000.0, 0.0, &extra, Some(1.0), Some(&e), 1.0, 20_000.0).is_none());
    }
}
