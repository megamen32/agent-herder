# Our own runner for the light jobs of agent-herder, see README.md. Kept small: the images of K3s share 20 GB with etcd.
FROM ghcr.io/actions/actions-runner:2.338.0@sha256:660f7b9d1e0007274f7c867e220b3c382137ef5a30d8e501a025ad50dbd5fb9d AS runner
RUN rm -rf /home/runner/externals/*_alpine /home/runner/k8s /home/runner/k8s-novolume

# As GitHub's ubuntu-latest.
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive ImageOS=ubuntu24 RUNNER_MANUALLY_TRAP_SIG=1 ACTIONS_RUNNER_PRINT_LOG_TO_STDOUT=1
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl gcc git iproute2 jq libc6-dev libicu74 libssl3t64 procps python3 python3-pip python3-venv \
      sqlite3 unzip xz-utils zstd \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1001 runner
COPY --from=runner --chown=runner:runner /home/runner /home/runner
COPY --chmod=755 guard.sh /opt/runner-guard.sh
# Only rustup: the job fetches the toolchain of rust-toolchain.toml by itself, as on GitHub's machines.
RUN curl -fsSL https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init -o /tmp/rustup-init \
    && chmod +x /tmp/rustup-init \
    && CARGO_HOME=/opt/cargo RUSTUP_HOME=/tmp/rustup /tmp/rustup-init -y --no-modify-path --default-toolchain none \
    && rm -rf /tmp/rustup-init /tmp/rustup
USER runner
WORKDIR /home/runner
# What a job writes goes to _work, which lives in memory (values.yaml), not to the SSD.
ENV PATH=/opt/cargo/bin:/usr/local/bin:/usr/bin:/bin ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/runner-guard.sh \
    CARGO_HOME=/home/runner/_work/.cargo RUSTUP_HOME=/home/runner/_work/.rustup \
    npm_config_cache=/home/runner/_work/.npm PIP_BREAK_SYSTEM_PACKAGES=1 PIP_NO_CACHE_DIR=1
CMD ["/home/runner/run.sh"]
