# Our own runner for the Rust jobs of agent-herder, see README.md.
FROM ghcr.io/actions/actions-runner:2.338.0@sha256:660f7b9d1e0007274f7c867e220b3c382137ef5a30d8e501a025ad50dbd5fb9d AS runner

# 22.04 as on GitHub's release job: a binary linked against a newer glibc does not start on the server.
FROM ubuntu:22.04
ENV DEBIAN_FRONTEND=noninteractive ImageOS=ubuntu22 RUNNER_MANUALLY_TRAP_SIG=1 ACTIONS_RUNNER_PRINT_LOG_TO_STDOUT=1
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential ca-certificates cmake curl git iproute2 jq libicu70 libssl-dev pkg-config procps python3 \
      python3-venv sqlite3 unzip xz-utils zstd \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1001 runner
COPY --from=runner --chown=runner:runner /home/runner /home/runner
COPY guard.sh /opt/runner-guard.sh
USER runner
WORKDIR /home/runner
ENV PATH=/home/runner/.cargo/bin:/usr/local/bin:/usr/bin:/bin ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/runner-guard.sh
# The version of rust-toolchain.toml; another one is fetched by rustup during the job.
RUN curl -fsSL https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init -o /tmp/rustup-init \
    && chmod +x /tmp/rustup-init && /tmp/rustup-init -y --profile minimal --default-toolchain 1.96.1 && rm /tmp/rustup-init
CMD ["/home/runner/run.sh"]
