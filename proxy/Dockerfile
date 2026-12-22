# QnapInfuse 自建元数据代签代理 Docker 镜像（复用单二进制 proxy 子命令）
FROM rust:1.85-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY web ./web
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/qnap-infuse /usr/local/bin/qnap-infuse

ENV PROXY_HOST=0.0.0.0
ENV PROXY_PORT=8787
EXPOSE 8787

ENTRYPOINT ["qnap-infuse", "proxy"]
