//! PV-Dienste-Plan gegen die Node-Vektoren.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::pv_provider_setup as ps;
use dvhub_vectors::Outcome;
use serde_json::Value;
use support::*;

const M: &str = "services/forecast/pv-provider-setup.js";

fn pvlib(v: &dvhub_vectors::Vector) -> bool {
    arg(v, 1).and_then(|o| o.get("pvlibAvailable")).is_some_and(|x| dvhub_forecast::js::truthy(Some(x)))
}

#[test]
fn plan_wie_node() {
    let setup = |v: &dvhub_vectors::Vector| ps::pv_provider_setup_json(arg(v, 0).unwrap_or(&Value::Null), pvlib(v));
    let plan = |v: &dvhub_vectors::Vector| ps::plan_pv_providers(arg(v, 0).unwrap_or(&Value::Null), pvlib(v)).to_json();
    // Aufnahmen mit `multi_plane_detailed` sind eine gewollte Abweichung (siehe tests/support) und werden unten geprüft.
    let old = |v: &dvhub_vectors::Vector| matches!(&v.outcome, Outcome::Returns(w) if w.to_string().contains(NODE_SKIP));
    replay(M, "pvProviderSetup", 10, |v| (!old(v)).then(|| Got::Ok(setup(v))));
    replay(M, "planPvProviders", 7, |v| (!old(v)).then(|| Got::Ok(plan(v))));
    let mut changed = 0;
    for (function, got) in [("pvProviderSetup", &setup as &dyn Fn(&dvhub_vectors::Vector) -> Value), ("planPvProviders", &plan)] {
        for v in load(M, function).iter().filter(|v| v.replayable() && old(v)) {
            let Outcome::Returns(w) = &v.outcome else { continue };
            let want = multi_plane_allowed(&strip_undefined(w));
            let have = got(v);
            assert!(dvhub_vectors::same(&want, &have), "{}: {:?}", v.src, dvhub_vectors::diff(&want, &have));
            changed += 1;
        }
    }
    assert!(changed >= 10, "{changed}");
}
