# Record of the lab cluster, with agents, credentials and wide reach

Like the agents record, with two more things in the charter. Two credentials
whose variable an agent cannot carry: growth-port reads its key from PORT,
which the platform sets for every agent, and growth-long from a name of 257
characters. And growth's reach lists 128 in-cluster hosts, h0.ns.svc to
h127.ns.svc, which are 256 host names once each is listed with its
.cluster.local name: the cases at the limit of one egress rule use them.
