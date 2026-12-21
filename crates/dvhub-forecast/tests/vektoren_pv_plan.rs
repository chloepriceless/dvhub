//! PV-Dienste-Plan gegen die Node-Vektoren.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::pv_provider_setup as ps;
use serde_json::Value;
use support::*;

const M: &str = "services/forecast/pv-provider-setup.js";

fn pvlib(v: &dvhub_vectors::Vector) -> bool {
    arg(v, 1).and_then(|o| o.get("pvlibAvailable")).is_some_and(|x| dvhub_forecast::js::truthy(Some(x)))
}

#[test]
fn plan_wie_node() {
    replay(M, "pvProviderSetup", 11, |v| ok(ps::pv_provider_setup_json(arg(v, 0).unwrap_or(&Value::Null), pvlib(v))));
    replay(M, "planPvProviders", 20, |v| ok(ps::plan_pv_providers(arg(v, 0).unwrap_or(&Value::Null), pvlib(v)).to_json()));
}
