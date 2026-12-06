#!/usr/bin/env python3
"""jwtcheck.py <token> <issuer> <audience> <ca file>: verify a token the way a
relying party does (Agent Substrate's docs/guides/actor-jwts.md) and print its
header and claims as JSON."""
import json
import ssl
import sys
import urllib.request

import jwt

token, issuer, audience, cafile = sys.argv[1:5]
ctx = ssl.create_default_context(cafile=cafile)


def get(url):
    with urllib.request.urlopen(url, context=ctx, timeout=20) as r:
        return json.load(r)


disc = get(issuer.rstrip("/") + "/.well-known/openid-configuration")
assert disc["issuer"] == issuer, ("discovery issuer differs", disc["issuer"])
jwks = get(disc["jwks_uri"])
header = jwt.get_unverified_header(token)
key = None
for k in jwks["keys"]:
    if k.get("kid") == header.get("kid"):
        key = jwt.PyJWK(k).key
assert key is not None, ("no key for kid", header.get("kid"), [k.get("kid") for k in jwks["keys"]])
claims = jwt.decode(token, key, algorithms=[header["alg"]], audience=audience, issuer=issuer)
print(json.dumps({"verified": True, "header": header, "claims": claims, "discovery": disc}, indent=2))
