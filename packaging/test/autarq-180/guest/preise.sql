insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit)
select 'price_ct_kwh','market','epex','raw',t,900,8+10*abs(sin(extract(epoch from t)/21600.0)),'ct/kWh'
from generate_series(date_trunc('hour',now()-interval '6 hours'), now()+interval '3 days', interval '15 minutes') t
on conflict do nothing;
select count(*), min(ts_utc), max(ts_utc) from timeseries_samples where series_key='price_ct_kwh';
