# Package the verified Linux release, not the developer's checkout.
# Ubuntu 26.04 supplies the glibc 2.43 ABI required by the Arch-built binary.
FROM ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd

RUN apt-get -o Acquire::Languages=none update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends openssl \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 65532 -g 65532 -m 0700 /var/lib/trusticanum

COPY BGE-small-LICENSE BGE-small-NOTICE.md /usr/share/doc/trusticanum/
COPY trusticanum trusticanum.sha256 entrypoint.sh /usr/local/bin/
RUN cd /usr/local/bin && sha256sum --check trusticanum.sha256 \
    && chmod 0755 trusticanum entrypoint.sh && trusticanum --version

# A private verification database can exceed the small /tmp tmpfs. Set
# TMPDIR to a different private disk-backed mount to isolate its I/O budget.
ENV HOME=/var/lib/trusticanum \
    TMPDIR=/var/lib/trusticanum \
    TRUSTICANUM_SERVER=/var/lib/trusticanum/state/workspace
USER 65532:65532
WORKDIR /var/lib/trusticanum
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/entrypoint.sh", "health"]
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
CMD ["start"]
