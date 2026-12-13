FROM ubuntu:18.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
 && apt-get install -y --no-install-recommends mysql-server-5.7 ca-certificates \
 && apt-get clean \
 && find /var/lib/apt/lists /var/lib/mysql -mindepth 1 -delete \
 && mkdir -p /var/lib/mysql /var/run/mysqld /certs \
 && chown mysql:mysql /var/run/mysqld
COPY certs/ca.pem certs/server-cert.pem certs/server-key.pem /certs/
RUN chown -R mysql:mysql /certs && chmod 600 /certs/server-key.pem
COPY tls.cnf /etc/mysql/mysql.conf.d/zz-tls.cnf
COPY entrypoint.sh /entrypoint.sh
RUN chmod +x /entrypoint.sh
EXPOSE 3306
ENTRYPOINT ["/entrypoint.sh"]
