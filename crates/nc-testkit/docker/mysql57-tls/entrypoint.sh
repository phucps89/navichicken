#!/bin/bash
set -e
PW="${MYSQL_ROOT_PASSWORD:-test}"
if [ ! -d /var/lib/mysql/mysql ]; then
  mysqld --initialize-insecure --user=mysql
  mysqld --user=mysql --skip-networking --socket=/var/run/mysqld/init.sock --ssl=0 &
  pid=$!
  for i in $(seq 60); do mysqladmin --socket=/var/run/mysqld/init.sock ping >/dev/null 2>&1 && break; sleep 1; done
  mysql --socket=/var/run/mysqld/init.sock -uroot <<SQL
CREATE DATABASE IF NOT EXISTS \`${MYSQL_DATABASE:-test}\`;
ALTER USER 'root'@'localhost' IDENTIFIED WITH mysql_native_password BY '${PW}';
CREATE USER 'root'@'%' IDENTIFIED WITH mysql_native_password BY '${PW}';
GRANT ALL ON *.* TO 'root'@'%' WITH GRANT OPTION;
FLUSH PRIVILEGES;
SQL
  mysqladmin --socket=/var/run/mysqld/init.sock -uroot -p"${PW}" shutdown
  wait $pid
fi
# Ubuntu's config logs to a file; mirror it to stderr so `docker logs` (and the
# test harness readiness wait) can see "ready for connections".
LOG=/var/log/mysql/error.log
mkdir -p /var/log/mysql && touch "$LOG" && chown mysql:mysql "$LOG"
tail -n0 -F "$LOG" >&2 &
exec mysqld --user=mysql
