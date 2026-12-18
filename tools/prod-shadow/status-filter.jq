# Filter für /api/status (Node und Rust gleich): nur kleine, vergleichbare Felder, keine Geheimnisse, keine Listen.
# Aufruf: jq -c --arg t0 MS --arg meta "HTTP SEK" -f status-filter.jq
def scal: if type == "object" then with_entries(select((.value | type) != "object" and (.value | type) != "array")) else . end;
{ t_ms: ($t0 | tonumber), http: ($meta | split(" ")[0]), http_s: ($meta | split(" ")[1] | tonumber),
  meter, victron: (.victron | scal), victron_errors: .victron.errors, gridVoltage,
  phaseLimitA: .gridConnection.phaseLimitA, limitSource: .gridConnection.limitSource,
  victronReadError: .gridConnection.victronReadError, dvRegs, dvControlValue, runtime,
  steuer: {
    ctrl: (.ctrl | scal), batteryActuators: .ctrl.batteryActuators,
    schedule: { active: .schedule.active, lastWrite: .schedule.lastWrite, manualOverride: .schedule.manualOverride,
                lastEvalAt: .schedule.lastEvalAt },
    emergencyStop, dcExportMode: (.dcExportMode | scal), dvSeqBudget,
    p14a: (.p14a | scal), peakShaving: (.peakShaving | scal), gridShare: (.gridShare | scal),
    epex: (.epex | scal), userEnergyPricing: (.userEnergyPricing | scal),
    multiGx: (.multiGx | scal), sungrowEms: (.sungrowEms | scal),
    systemWarnings: [(.systemWarnings // [])[] | .id], isDay
  } }
