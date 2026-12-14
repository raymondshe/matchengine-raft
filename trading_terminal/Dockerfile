# Multi-stage build: Vite/React SPA -> nginx static server + reverse proxy.
# The frontend never depends on the Rust crates; this image only ships
# dist/ plus the nginx proxy config.

FROM docker.io/library/node:22-alpine@sha256:2dcba0c1231f6aeb65339ab6c76a46f4c1e5f697de5a48243abdcbf50edbc498 AS build
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY . .
RUN npm run build

FROM ghcr.io/nginxinc/nginx-unprivileged:1.27-alpine@sha256:e234d4f7e346c098f7b22245690372382aded5be988611eb2c53ae62231eece7
COPY --from=build /app/dist /usr/share/nginx/html
COPY nginx/default.conf.template /etc/nginx/templates/default.conf.template
# The deployment runs as UID 10001 (the control-plane convention), while the
# stock image owns the config directory as root. Make the template output
# directory writable so the entrypoint can render default.conf at startup.
USER root
RUN chown -R 10001:10001 /etc/nginx/conf.d /etc/nginx/templates
USER nginx
ENV MD_UPSTREAM=http://global-marketdata.match-eu-1.svc.cluster.local:24804 \
    MD_OPTIONS_UPSTREAM=http://127.0.0.1:9 \
    DESK_UPSTREAM=http://orders.match-eu-1.svc.cluster.local:24300 \
    DNS_UPSTREAM=127.0.0.11
EXPOSE 8080
