# The sample agent: an HTTP server on port 80 with /healthz that writes a file
# under /data. See server.py.
FROM python:3.13-alpine
COPY server.py /srv/server.py
EXPOSE 80
ENTRYPOINT ["python3", "-u", "/srv/server.py"]
