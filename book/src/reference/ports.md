# Ports

| Port | Service | Who connects |
|---|---|---|
| 8080 | api: API (gRPC, gRPC-Web) and web client | users, API clients (TLS terminated by api, e.g. the all-in-one, or by a proxy or ingress) |
| 8443 (packages: 9443) | agent gateway: gRPC over mTLS | regops agents |
| 9090 (or per service) | health and metrics | probes, Prometheus — private network only |
| 5672 / 5671 | RabbitMQ AMQP / AMQPS | every service |
| 5552 / 5551 | RabbitMQ streams / with TLS | runners, api |
| 15672 / 15671 | RabbitMQ management API | regencyctl |
| 5984 / 6984 | CouchDB HTTP / HTTPS | every service but the runner (central configuration only) |
| 22 (or other) | SSH | runners → agentless hosts |
| 443/UDP (or other) | SSHOQ | runners → agentless hosts |

Packaged configurations use distinct health ports per service so several
services can share a machine: recorder 9091, scheduler 9092, runner 9093,
api 9094, agent gateway 9095, sourcesync 9096, notifier 9097; the
all-in-one's Ansible runner 9098.
