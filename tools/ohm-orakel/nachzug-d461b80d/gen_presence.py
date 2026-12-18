#!/usr/bin/env python3
"""Orakel-Vektoren fuer `forecast_presence` (Python OHMRAKEL fab6332f, prediction/presence.py) fuer den Rust-Port.

Aufruf im Container: gen_presence.py CASES.json OUT.json.  Ruft die reine Funktion `forecast_presence` auf (kein EOS-Zustand).
Gleitkommazahlen sind JSON-Strings (Python repr), Zeiten ganze Unix-Sekunden, Fehler als {"error": Text}.
"""
import json
import math
import os
import random
import sys
import tempfile
from datetime import datetime
from zoneinfo import ZoneInfo

HOME = tempfile.mkdtemp(prefix="ohmpres-")
for sub in ("home", "config", "data"):
    os.makedirs(f"{HOME}/{sub}")
open(f"{HOME}/config/EOS.config.json", "w").write("{}")
os.environ.update(HOME=f"{HOME}/home", EOS_DIR=HOME, EOS_CONFIG_DIR=f"{HOME}/config", EOS_DATA_DIR=f"{HOME}/data", EOS_LOGGING__CONSOLE_LEVEL="ERROR")
sys.dont_write_bytecode = True

from akkudoktoreos.measurement.quality import MeasurementSample, SampleQuality  # noqa: E402
from akkudoktoreos.prediction.presence import (  # noqa: E402
    PresenceAbsence, PresenceCommonSettings, PresenceCorrection, forecast_presence)
from akkudoktoreos.utils.datetimeutil import to_datetime  # noqa: E402

KEY = "away"


def f(x):
    return None if x is None else repr(float(x))


def venc(v):
    """Wert 0.0/1.0 als Ganzzahl, sonst als Text (repr)."""
    return int(v) if v in (0.0, 1.0) else repr(float(v))


def dt(epoch):
    return to_datetime(float(epoch), in_timezone="UTC")


def epoch(text):
    return int(datetime.fromisoformat(text).timestamp())


def household(rng, tz, now, days, away, step=600, flicker=0.1, gaps=(), noise=0.03):
    """Messreihe eines Anwesenheitssensors: alle `step` s ein Wert; Werktags `away` (Stunden von, bis) leer, nachts und am Wochenende da."""
    zone = ZoneInfo(tz)
    out = []
    t = now - days * 86400
    t -= t % step
    skip_until = 0
    while t <= now:
        loc = datetime.fromtimestamp(t + step / 2, zone)
        wd = loc.weekday()
        home = True
        if away is not None and wd < 5 and away[0] <= loc.hour < away[1]:
            home = False
        if rng.random() < noise:
            home = not home
        in_gap = any(a <= t < b for a, b in gaps)
        if not in_gap:
            v = 1.0 if (home and rng.random() > flicker) else 0.0
            out.append((int(t), v, "measured"))
        t += step
    return out


DEFAULTS = dict(history_days=56, minimum_support_days=7, allow_provisional_setback=False, sample_max_age_seconds=3600, occupancy_hold_seconds=600,
                absence_delay_seconds=1800, local_correction_seconds=3600, recency_half_life_days=21.0, minimum_bucket_coverage=0.8,
                absence_probability_threshold=0.2, absence_return_hold_minutes=120)


def settings_of(over):
    kw = {**DEFAULTS, **over}
    return PresenceCommonSettings.model_validate({"provider": "PresenceHistory", "zones": {"living": {"measurement_key": KEY}}, **kw}), kw


def vector(name, *, tz, samples, now, starts, over=None, correction=None, absences=None, ignore_windows=(), first_interval_end=None, other_key=()):
    settings, kw = settings_of(over or {})
    ms = [MeasurementSample(date_time=dt(t), key=KEY, value=v, quality=SampleQuality(status=s)) for t, v, s in samples]
    ms += [MeasurementSample(date_time=dt(t), key="other", value=v) for t, v in other_key]
    corr = None
    if correction is not None:
        corr = PresenceCorrection(zone_id="living", kind=correction["kind"], issued_at=dt(correction["issued"]), valid_until=dt(correction["until"]))
    abs_objs = None
    abs_in = None
    if absences is not None:
        abs_objs = [PresenceAbsence(start=dt(a), end=None if b is None else dt(b)) for a, b in absences]
        abs_in = [[a, b] for a, b in absences]
    inp = {"measurement_key": KEY, "timezone": tz, "now": now, "starts": starts, "samples": [[t, venc(v)] if s == "measured" else [t, venc(v), s] for t, v, s in samples],
           "other_key_samples": [[t, venc(v)] for t, v in other_key],
           "settings": {k: (f(v) if isinstance(v, float) else v) for k, v in kw.items()},
           "correction": None if correction is None else {**correction},
           "absences": abs_in, "ignore_windows": [list(w) for w in ignore_windows], "first_interval_end": first_interval_end}
    try:
        res = forecast_presence(ms, measurement_key=KEY, now=dt(now), starts=[dt(s) for s in starts], timezone_name=tz, settings=settings,
                                correction=corr, absences=abs_objs, ignore_windows=ignore_windows,
                                first_interval_end=None if first_interval_end is None else dt(first_interval_end))
        out = [{"start": int(e.date_time.timestamp()), "probability": f(e.probability), "historical_probability": f(e.historical_probability),
                "probability_upper": f(e.probability_upper), "support_days": e.support_days, "history_is_provisional": e.history_is_provisional,
                "require_comfort": e.require_comfort, "source": e.source} for e in res]
        return {"name": name, "input": inp, "expect": {"estimates": out}}
    except Exception as e:  # ValueError der Eingabepruefung
        return {"name": name, "input": inp, "expect": {"error": str(e), "type": type(e).__name__}}


def quarter_starts(obs, first_quarter, grid_start, count_quarters):
    start_index = max((first_quarter - grid_start) // 900, 0)
    starts = [grid_start + i * 900 for i in range(start_index, count_quarters)]
    starts[0] = obs
    return starts


def hash_idx(name):
    return sum(map(ord, name))


def main():
    cases = json.load(open(sys.argv[1]))
    vectors = []
    for c in cases:
        away = {"default": (12, 17)}.get(c["away"]) if isinstance(c["away"], str) else (None if c["away"] is None else tuple(c["away"]))
        for k, delta in enumerate((0, 450)[hash_idx(c["name"]) % 2:][:1]):
            obs = epoch(c["start"]) + delta
            interval = c["interval"]
            grid_start = epoch(c["start"])
            first_quarter = obs - obs % 900
            total = (c["horizon"] * 3600 // interval) * (interval // 900)
            starts = quarter_starts(obs, first_quarter, grid_start, total)
            rng = random.Random(f"{c['name']}-{k}")
            samples = household(rng, c["tz"], obs, 28, away)
            vectors.append(vector(f"fixture:{c['name']}:obs+{delta}", tz=c["tz"], samples=samples, now=obs, starts=starts,
                                  first_interval_end=first_quarter + 900 if delta else None))
    # ---------------- gezielte Randfaelle
    tz = "Europe/Berlin"
    base = epoch("2026-09-16T10:00:00+02:00")
    rng = random.Random("rand")
    full = household(rng, tz, base, 28, (12, 17))
    st = [base + 900 * i for i in range(96)]
    vectors.append(vector("rand:56-tage-vollstaendig", tz=tz, samples=household(random.Random(56), tz, base, 56, (12, 17)), now=base, starts=st))
    vectors.append(vector("rand:leere-historie", tz=tz, samples=[], now=base, starts=st))
    vectors.append(vector("rand:ein-halber-tag", tz=tz, samples=household(random.Random(1), tz, base, 0.5, (12, 17)), now=base, starts=st))
    vectors.append(vector("rand:zwei-tage-vorlaeufig", tz=tz, samples=household(random.Random(2), tz, base, 2, (12, 17)), now=base, starts=st))
    vectors.append(vector("rand:zwei-tage-vorlaeufig-absenken-erlaubt", tz=tz, samples=household(random.Random(2), tz, base, 2, (12, 17)), now=base, starts=st, over={"allow_provisional_setback": True}))
    vectors.append(vector("rand:sieben-tage-genau", tz=tz, samples=household(random.Random(3), tz, base, 7, (12, 17)), now=base, starts=st))
    vectors.append(vector("rand:luecke-3-tage", tz=tz, samples=household(random.Random(4), tz, base, 30, (12, 17), gaps=[(base - 5 * 86400, base - 2 * 86400)]), now=base, starts=st))
    vectors.append(vector("rand:luecke-letzte-stunde", tz=tz, samples=household(random.Random(5), tz, base, 30, (12, 17), gaps=[(base - 3600, base + 1)]), now=base, starts=st))
    vectors.append(vector("rand:sensor-aktuell-anwesend", tz=tz, samples=full + [(base - base % 600 + 60, 1.0, "measured")], now=base - base % 600 + 90, starts=[base - base % 600 + 90] + [base + 900 * i for i in range(1, 96)]))
    vectors.append(vector("rand:sensor-lange-abwesend", tz=tz, samples=[s for s in full if s[0] < base - 7200] + [(base - 7200 + 600 * i, 0.0, "measured") for i in range(0, 13)], now=base, starts=st))
    vectors.append(vector("rand:sensor-veraltet", tz=tz, samples=[s for s in full if s[0] < base - 5000], now=base, starts=st))
    vectors.append(vector("rand:sensor-ungueltig-letzter-wert", tz=tz, samples=full + [(base - 60, 0.5, "measured")], now=base, starts=st))
    vectors.append(vector("rand:geschaetzte-werte-zaehlen-nicht", tz=tz, samples=[(t, v, "estimated" if i % 7 == 0 else s) for i, (t, v, s) in enumerate(full)], now=base, starts=st))
    dup = full + [(full[-3][0], 1.0 - full[-3][1], "measured"), (full[-10][0], full[-10][1], "invalid")]
    vectors.append(vector("rand:doppelte-zeitstempel-letzter-gewinnt", tz=tz, samples=dup, now=base, starts=st))
    vectors.append(vector("rand:fremder-schluessel-wird-ignoriert", tz=tz, samples=full, now=base, starts=st, other_key=[(base - 100 * i, 1.0) for i in range(1, 50)]))
    vectors.append(vector("rand:halte-null", tz=tz, samples=full, now=base, starts=st, over={"occupancy_hold_seconds": 0}))
    vectors.append(vector("rand:halbwertszeit-kurz", tz=tz, samples=full, now=base, starts=st, over={"recency_half_life_days": 3.0}))
    vectors.append(vector("rand:abdeckung-streng", tz=tz, samples=full, now=base, starts=st, over={"minimum_bucket_coverage": 1.0, "sample_max_age_seconds": 600}))
    vectors.append(vector("rand:schwelle-hoch", tz=tz, samples=full, now=base, starts=st, over={"absence_probability_threshold": 0.49}))
    vectors.append(vector("rand:stoerfenster-nachts", tz=tz, samples=full, now=base, starts=st, ignore_windows=[("01:00", "03:00")]))
    vectors.append(vector("rand:stoerfenster-ueber-mitternacht", tz=tz, samples=full, now=base, starts=st, ignore_windows=[("22:00", "02:00"), ("12:00", "13:00")]))
    vectors.append(vector("rand:lokale-korrektur-kurz", tz=tz, samples=full, now=base, starts=st, over={"local_correction_seconds": 900}))
    # Zeitumstellung
    for label, day, tzname in [("fruehjahr-berlin", "2026-03-29T10:00:00+02:00", "Europe/Berlin"), ("herbst-berlin", "2026-10-25T10:00:00+01:00", "Europe/Berlin"),
                               ("herbst-vorabend-berlin", "2026-10-24T22:00:00+02:00", "Europe/Berlin"), ("fruehjahr-london", "2026-03-29T00:30:00+00:00", "Europe/London"),
                               ("herbst-helsinki", "2026-10-25T01:00:00+03:00", "Europe/Helsinki"), ("utc", "2026-09-16T10:00:00+00:00", "UTC")]:
        n = epoch(day)
        h = household(random.Random(label), tzname, n, 28, (12, 17))
        vectors.append(vector(f"rand:zeit-{label}", tz=tzname, samples=h, now=n, starts=[n + 900 * i for i in range(96)]))
        vectors.append(vector(f"rand:zeit-{label}-48h", tz=tzname, samples=h, now=n, starts=[n + 900 * i for i in range(192)]))
    # gemeldete Abwesenheiten
    for label, ab in [("ganz", [(base - 3600, base + 86400 * 2)]), ("teil", [(base + 7200, base + 14400)]), ("offen", [(base + 3600, None)]),
                      ("rueckkehr-jetzt", [(base - 86400, base + 1800)]), ("rueckkehr-haltezeit", [(base - 86400, base - 3600)]),
                      ("zwei", [(base + 3600, base + 7200), (base + 20000, base + 30000)]), ("im-lernfenster", [(base - 10 * 86400, base - 8 * 86400)])]:
        vectors.append(vector(f"rand:abwesenheit-{label}", tz=tz, samples=full, now=base, starts=st, absences=ab))
    vectors.append(vector("rand:abwesenheit-sensor-gewinnt", tz=tz, samples=full + [(base - 30, 1.0, "measured")], now=base, starts=st, absences=[(base - 3600, base + 86400)]))
    vectors.append(vector("rand:abwesenheit-rueckkehr-120min-null", tz=tz, samples=full, now=base, starts=st, absences=[(base - 86400, base - 3600)], over={"absence_return_hold_minutes": 0}))
    # manuelle Korrekturen
    for label, kind, issued, until in [("komfort", "comfort", base - 600, base + 7200), ("weg", "away", base - 600, base + 7200), ("abgelaufen", "away", base - 7200, base - 600),
                                      ("zukunft", "comfort", base + 600, base + 7200), ("weg-halbe-stunde-teil", "away", base - 600, base + 1800 + 450)]:
        vectors.append(vector(f"rand:korrektur-{label}", tz=tz, samples=full, now=base, starts=st, correction={"kind": kind, "issued": issued, "until": until}))
    vectors.append(vector("rand:korrektur-weg-sensor-anwesend", tz=tz, samples=full + [(base - 30, 1.0, "measured")], now=base, starts=st, correction={"kind": "away", "issued": base - 600, "until": base + 7200}))
    # erste Teilviertelstunde
    now2 = base + 450
    st2 = [now2] + [base + 900 * i for i in range(1, 96)]
    vectors.append(vector("rand:teilviertel", tz=tz, samples=full, now=now2, starts=st2, first_interval_end=base + 900))
    vectors.append(vector("rand:teilviertel-nur-eine", tz=tz, samples=full, now=now2, starts=[now2], first_interval_end=base + 900))
    # Fehler der Eingabepruefung
    vectors.append(vector("fehler:start-vor-jetzt", tz=tz, samples=full, now=base, starts=[base - 900] + st[1:]))
    vectors.append(vector("fehler:start-nicht-aufsteigend", tz=tz, samples=full, now=base, starts=[base, base + 900, base + 900]))
    vectors.append(vector("fehler:zu-viele-starts", tz=tz, samples=full, now=base, starts=[base + 900 * i for i in range(289)]))
    vectors.append(vector("fehler:erstes-intervall-zu-lang", tz=tz, samples=full, now=now2, starts=st2, first_interval_end=base + 1800))
    vectors.append(vector("fehler:erstes-intervall-vor-start", tz=tz, samples=full, now=now2, starts=st2, first_interval_end=now2))
    vectors.append(vector("fehler:erstes-intervall-ohne-starts", tz=tz, samples=full, now=now2, starts=[], first_interval_end=base + 900))
    vectors.append(vector("rand:ohne-starts", tz=tz, samples=full, now=base, starts=[]))
    vectors.append(vector("rand:ein-start-jetzt", tz=tz, samples=full, now=base, starts=[base]))
    json.dump({"schema": 1, "source": "eos-fork dvhub/ohmrakel42-release fab6332f prediction/presence.py forecast_presence", "vectors": vectors}, open(sys.argv[2], "w"), separators=(",", ":"), allow_nan=False)
    errs = sum(1 for v in vectors if "error" in v["expect"])
    print(len(vectors), "Vektoren,", errs, "Fehlervektoren")


main()
