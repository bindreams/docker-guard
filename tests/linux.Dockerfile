# syntax=docker/dockerfile:1

# Runs the tests on a machine that is not Linux. `tests/real_docker.rs` needs the `docker` command.
FROM docker:cli@sha256:cc8dfc3346c62e18fef4a763004e6a4a09edbe23c2796b5a531bc416fea27439 AS cli

FROM rust:1.100.1@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f
COPY --from=cli /usr/local/bin/docker /usr/local/bin/docker
