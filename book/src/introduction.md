# Introduction

**regency** is a fleet-scale control plane for configuration management. You
describe what your machines should look like (*desired states*), regency
checks them (*Assess*) and fixes them (*Apply*), records every report,
and offers a nice graphical live view.

It is built on 2 battle-tested tools: **RabbitMQ** for internal communications, **CouchDB**
for storage. The rest are rust-written stateless and scalable components. 

<p align="center"><img src="images/architecture.svg" alt="regency architecture" width="900" /></p>

## What you get

- **Hosts selected by labels, PromQL-style.** No host lists to maintain.
  Each host carries labels, and each assignment selects its hosts as a
  Kubernetes Service selects pods, with selectors written like in PromQL
  (`{role="web", env=~"prod|staging"}`). Label a host `role=web` and it
  gets the web desired states. A host's assignments add up by priority,
  and regency reports conflicts between them (see
  [Assignments](operations/assignments.md)).
- **Two ways to manage a host.** *Agentless* hosts are reached by regency's
  runners over SSH or SSHOQ (SSH over QUIC); nothing is installed on them.
  *Agent-based* hosts run the small [regops](https://github.com/regent-project/regops)
  agent, which pulls its desired state from Git, applies it itself and
  reports to regency. Both kinds show up the same way.
- **GitOps or UI.** Hosts, desired states and assignments come from Git
  repositories (synced automatically), from the API, or from the web UI.
- **No single point of failure.** Every service runs as several replicas;
  RabbitMQ and CouchDB run as clusters.
- **Security that grows with you.** Four security levels, from *open* (try
  it, look inside) to *hardened* (mutual TLS everywhere, TLS 1.3, short-lived
  credentials), set per service, inside and outside.
- **Built for operations.** Structured JSON logs ready for Elasticsearch or
  Loki, Prometheus metrics, health endpoints, packages for Debian, Red Hat
  and Windows, container images, a Helm chart.

## How to read this book

- New to regency: read [Concepts](concepts/regent-sdk.md), then the
  [Quick start](getting-started/quick-start.md): one command starts a
  complete regency on your machine.
- Planning a production deployment: [Architecture](architecture/overview.md),
  then [Deployment](deployment/overview.md) and
  [Security levels](operations/security.md).
- Running regency day to day: [Operations](operations/configuration.md).

regency is open source (Apache-2.0). Where a page states how regency behaves, a
*source* link leads to the code doing it, in the release it was checked against.
