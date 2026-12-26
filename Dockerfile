FROM docker.io/library/rust:1.93.1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY migrations migrations
COPY ui/index.html ui/app.js ui/style.css ./ui/
COPY src src
RUN cargo build --locked --release --jobs 8 && strip target/release/rustflow

FROM docker.io/library/debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends python3-minimal libseccomp2 libpython3-stdlib && apt-get clean
COPY --from=build /src/target/release/rustflow /usr/local/bin/rustflow
USER 65532:65532
EXPOSE 5678 17868 17869
ENTRYPOINT ["/usr/local/bin/rustflow"]
CMD ["master","--bind","0.0.0.0:5678"]
