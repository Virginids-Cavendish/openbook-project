FROM rust:bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release --no-default-features

FROM debian:bookworm-slim
WORKDIR /opt/obl
ENV OBL_DATA=/opt/obl/data
RUN useradd --uid 1000 --create-home reader && mkdir data && chown reader:reader data
COPY --from=build /build/target/release/openbook-server /usr/local/bin/openbook-server
COPY web ./web
COPY demo ./demo
USER reader
EXPOSE 8787
ENTRYPOINT ["openbook-server"]
CMD ["serve","--host","0.0.0.0","--site-only"]
