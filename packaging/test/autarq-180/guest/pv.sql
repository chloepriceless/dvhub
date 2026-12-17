insert into pv_forecasts(model,ts_utc,power_w,confidence)
select 'solcast', t, greatest(0, 18000*sin(pi()*(extract(hour from t at time zone 'Europe/Berlin')+extract(minute from t)/60.0-8)/8.0)), 0.7
from generate_series(date_trunc('hour',now()-interval '6 hours'), now()+interval '3 days', interval '15 minutes') t
on conflict (model, ts_utc) do update set power_w=excluded.power_w, fetched_at=now();
select count(*) from pv_forecasts;
