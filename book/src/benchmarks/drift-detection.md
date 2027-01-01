# Drift detection: Regent and Ansible

How long does it take to tell whether a server still matches its desired
state, without changing anything?

![Four terminals check the same server in real time. Regent finishes in 0.8 s, Ansible with Mitogen in 16.8 s, Ansible tuned in 34.3 s, Ansible default in 41.4 s. A checklist fills in as they go: all four find the same 10 drifts](../images/benchmark-drift.gif)

*Real time. The four runs were recorded one after the other, then played
together.*

## Time to check one server

| | Regent | Ansible, Mitogen | Ansible, tuned | Ansible, default |
|---|---|---|---|---|
| No drift, 1 ms network | **0.7 s** | 11.7 s | 29.4 s | 36.4 s |
| 10 drifts, 1 ms network | **0.7 s** | 14.7 s | 31.7 s | 38.8 s |
| No drift, 10 ms network | **0.9 s** | 14.3 s | 32.1 s | 46.5 s |
| No drift, 50 ms network | **2.0 s** | 16.6 s | 45.1 s | 92.7 s |

## Resources used

No drift, 1 ms network:

| | Regent | Ansible, Mitogen | Ansible, tuned | Ansible, default |
|---|---|---|---|---|
| CPU time on the server | **0.7 s** | 7.3 s | 24.6 s | 27.1 s |
| CPU time on the controller | **0.1 s** | 5.0 s | 6.9 s | 9.7 s |
| Memory on the controller | **2 MiB** | 112 MiB | 66 MiB | 66 MiB |
| Data sent to the server | **28 KiB** | 535 KiB | 8.6 MiB | 8.9 MiB |

Medians of 5 runs. The recording is a single run, so its times differ a little.

- **The server:** one Debian 13 container running a web application and its
  database. Controller and server share one laptop, so compare the tools with
  each other rather than reading the times as absolute.
- **Regent:** [reg](https://github.com/regent-project/reg) 0.17.0,
  `reg -m assess`. This measures the engine regency uses, not regency itself.
- **Ansible:** ansible-core 2.22.1, `ansible-playbook --check`. *Tuned* means
  pipelining on and fact gathering off; *Mitogen* adds the Mitogen 0.3.55
  plugin to that, a kind of plugin ansible-core has deprecated and plans to
  remove.
- **Same checks, small differences:** Ansible also reads the owner and mode of
  the files it templates, and opens the apt cache where Regent asks
  `dpkg-query`. Regent locks the server for the run; Ansible does not.
