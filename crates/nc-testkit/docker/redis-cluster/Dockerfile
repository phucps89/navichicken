# TEST-ONLY IMAGE: a three-primary Redis Cluster (no replicas, no password)
# for nc-testkit integration tests. Never run it anywhere but a local test
# machine/CI.
FROM redis:7.2

COPY start.sh /usr/local/bin/nc-redis-cluster-start
RUN chmod 755 /usr/local/bin/nc-redis-cluster-start

EXPOSE 7000 7001 7002
ENTRYPOINT ["/usr/local/bin/nc-redis-cluster-start"]
