#!/bin/sh
# sql.sh [psql-Argumente] — psql als postgres im Container (Eingabe über stdin oder -c); nie ein Pager
exec chroot /img su-exec postgres env PAGER=cat PSQL_PAGER=cat psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -v ON_ERROR_STOP=1 "$@"
