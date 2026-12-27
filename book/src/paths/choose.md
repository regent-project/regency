# Choose your path

regency serves people with different daily jobs. The rest of this book is
organized by topic; the guides below pick, for each job, the pages to read
first and the order to read them in. Every guide ends with
[AI agents and safety](ai-agents.md): what an automated agent may do in
regency, and how you keep it in check.

| You are… | You want to… | Start with |
|---|---|---|
| a **system administrator** | keep servers in a known state, see what drifted, fix it, without learning a new stack | [Sysadmin guide](sysadmin.md) |
| a **DevOps engineer** | keep the fleet's state in Git, review it like code, let commits reach hosts on their own | [DevOps guide](devops.md) |
| an **SRE** | run regency itself reliably, roll changes out safely, alert and recover | [SRE guide](sre.md) |
| an **HPC administrator** | find the node that differs before a job fails on it | [HPC clusters](hpc.md) |
| coming from **Ansible, Puppet, Salt or Chef** | reuse what you have and compare side by side | [Migrating to regency](../operations/migration.md) |

Whatever the path, the words are the same everywhere:
**Assess** checks a host against its desired state without changing it,
**Apply** fixes what differs. The [glossary](../concepts/glossary.md) has
the rest.
