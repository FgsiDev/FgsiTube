# Stage 1: build frontend React (Vite)
FROM node:22-slim AS frontend
WORKDIR /src/frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY frontend ./
RUN npm run build

# Stage 2: build backend Rust (frontend/dist di-embed ke binary)
FROM rust:1-slim AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY --from=frontend /src/frontend/dist ./frontend/dist
RUN cargo build --release

# Stage 3: runtime
FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ffmpeg ca-certificates curl python3 \
 && curl -L https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp \
      -o /usr/local/bin/yt-dlp \
 && chmod a+rx /usr/local/bin/yt-dlp \
 && apt-get purge -y curl && apt-get autoremove -y \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/fgsitube /usr/local/bin/fgsitube
ENV PORT=8081 DOWNLOAD_DIR=/downloads CONFIG_FILE=/data/fgsitube-config.json ADMIN_TOKEN_FILE=/data/admin-token.txt COOKIES_DIR=/data/cookies SESSIONS_FILE=/data/sessions.json
VOLUME ["/downloads", "/data"]
EXPOSE 8081
CMD ["fgsitube"]
