# Docker Compose

`deploy/compose/quickstart.yaml` runs the all-in-one image with single-node
RabbitMQ and CouchDB: see [Quick start](../getting-started/quick-start.md).

For a compose deployment closer to production, run one container per
service from the per-service images (`ghcr.io/regent-project/regency-<service>`,
one per component and release, also tagged `<major>.<minor>` and `latest`),
configured with environment variables:

```yaml
services:
  api:
    image: ghcr.io/regent-project/regency-api:<version>
    environment:
      REGENCY_INSTANCE: api-1
      REGENCY_SECURITY_INTERNAL: "1"
      REGENCY_SECURITY_EXTERNAL: "2"
      REGENCY_RABBITMQ_URL: amqp://rabbitmq:5672
      REGENCY_RABBITMQ_STREAM_HOST: rabbitmq
      REGENCY_RABBITMQ_USERNAME: regency-api
      REGENCY_COUCHDB_URL: http://couchdb:5984
      REGENCY_COUCHDB_USERNAME: regency-api
      REGENCY_API_TLS_OFFLOADED: "true"     # behind your TLS proxy
    volumes:
      - ./config/api.toml:/etc/regency/api.toml:ro   # secret references, TLS files
      - ./secrets:/etc/regency/secrets:ro
    restart: always
```

- Every image reads `/etc/regency/<service>.toml` when present; environment
  variables override any key (`REGENCY_<SECTION>_<KEY>`).
- `restart: always` is required: services exit to apply a new central
  configuration.
- Run `regencyctl` once with the `regency-regencyctl` image (its default
  command is `init`).

## One component on its own: a runner in another zone

Every image runs one binary, so a single component can run anywhere it
reaches RabbitMQ (5672, and 5552 for streams) and CouchDB (5984). The
usual case is an extra **runner** next to hosts the others cannot reach (a
DMZ, another site), in its own [pool](../operations/hosts.md).

`runner.toml`:

```toml
instance = "runner-dmz-1"

[security]                 # both default to 3, which needs TLS everywhere
internal = 1
external = 1

[rabbitmq]
url = "amqp://rabbitmq.example:5672"
stream_host = "rabbitmq.example"
username = "regency-runner"
password = { SecRef = "RABBITMQ_PASSWORD", Provider = "env" }

[couchdb]
url = "http://couchdb.example:5984"
username = "regency-runner"
password = { SecRef = "COUCHDB_PASSWORD", Provider = "env" }

[runner]
pool = "dmz"                                  # hosts whose definition names pool "dmz"
ssh_key = "/var/lib/regency/runner-ssh-key"   # generated at first start
```

```bash
docker run -d --name runner-dmz --restart always \
  -v "$PWD/runner.toml:/etc/regency/runner.toml:ro" \
  -v runner-dmz:/var/lib/regency \
  -e RABBITMQ_PASSWORD=... -e COUCHDB_PASSWORD=... \
  ghcr.io/regent-project/regency-runner:latest
```

- Passwords are [secret references](../operations/configuration.md#secrets),
  never plain `REGENCY_*` variables: here they come from the environment.
  Next to the quick start, the `regency-runner` account's passwords are
  generated files of the all-in-one:
  `docker compose -f deploy/compose/quickstart.yaml exec regency cat /var/lib/regency/secrets/runner.rabbitmq`
  (and `runner.couchdb`).
- The quick start publishes only 8080 and 8443. To try a lone runner on
  the same machine, attach it to its network (`--network
  regency-quickstart_default`) and use `amqp://rabbitmq:5672`,
  `stream_host = "rabbitmq"` and `http://couchdb:5984`.
- `--restart always` is required: services exit to apply a new central
  configuration.
- Its SSH public key is in the web UI (*Hosts → Add host*) once it runs;
  add it to the hosts' `authorized_keys`.
- `regency-runner-ansible` works the same way and runs Ansible tasks
  (pool `ansible` unless set).

The other images follow the same pattern: `regency-frontend` serves the
web client alone on port 8080 (`REGENCY_API_URL`: api's address, empty =
same origin), and `regency-regencyctl` is also the remote CLI, keeping its
sign-in in the volume:

```bash
docker run --rm -it -v regencyctl:/var/lib/regency \
  ghcr.io/regent-project/regency-regencyctl:latest login https://regency.example.com
```
