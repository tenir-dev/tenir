# Record of the lab cluster, with an accepted agent that already breaks one limit

Like agents-accepted, except that the charter's growth-openai credential sits on
api.example.net. digest-bot lists api.openai.com and 128 in-cluster hosts, which
are 256 host names only while api.openai.com is the model's host and has no rule of
its own. With the credential on another host the agent makes 257 host names, one
more than a rule holds: a fault in the base, from a charter merged before the gate
checked it. The cases of a charter change use it to show that an old fault holds
nothing up, and hides no new one.
