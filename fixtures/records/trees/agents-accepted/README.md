# Record of the lab cluster, with agents, credentials and wide reach

Like the agents record, with two more things in the charter. Two more credentials:
growth-spare reads its key from SPARE_API_KEY, a variable an agent can carry, so the
cases that move both agents onto it are allowed; growth-long reads its key from a name
of 257 characters, which an agent cannot carry if a charter change gives it that name.
growth-openai, which both accepted agents reach, reads OPENAI_API_KEY from
api.openai.com. And growth's reach lists 128 in-cluster hosts, h0.ns.svc to
h127.ns.svc, which are 256 host names once each is listed with its
.cluster.local name: digest-bot lists them with api.openai.com, the model's host, which has no
rule of its own, so the cases at the limit of one egress rule use them. The charter has no
credential that reads PORT: the cases that make one read PORT or SSL_CERT_FILE change the
charter.
