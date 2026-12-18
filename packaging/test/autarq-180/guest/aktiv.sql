select now()-query_start as dauer, state, wait_event, left(regexp_replace(query, '\s+', ' ', 'g'), 110) as q
from pg_stat_activity where pid<>pg_backend_pid() and backend_type='client backend';
