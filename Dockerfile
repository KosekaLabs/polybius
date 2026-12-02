# Polybius in a container: the server and its web client from a release's archive, run as an unprivileged user, its
# data in the volume /data. The release workflow (.github/workflows/release.yaml) builds it from the archives it just
# made, for x86-64 and ARM64; by hand, from archives tools/release-archive.sh made in dist-release/:
#
#   docker buildx build --platform linux/amd64,linux/arm64 -t polybius .
#   docker run -d -p 3500:3500 -v polybius:/data polybius
#
# A container is updated by pulling a newer image: Polybius does not replace its own files there (POLYBIUS_UPDATES).
# The agents' work is contained by Bubblewrap, which needs user namespaces: a container started without them (the
# default seccomp profile of some engines) runs Polybius without agents that work in repositories.
FROM alpine:3.22 AS unpack
ARG TARGETARCH
COPY dist-release/ /tmp/dist/
RUN case "$TARGETARCH" in \
		amd64) arch=x86_64 ;; \
		arm64) arch=aarch64 ;; \
		*) echo "no release is built for $TARGETARCH" >&2; exit 1 ;; \
	esac \
	&& set -- /tmp/dist/polybius-v*-"$arch"-unknown-linux-musl.tar.gz \
	&& [ "$#" -eq 1 ] && [ -f "$1" ] \
	&& mkdir -p /opt/polybius \
	&& tar -xzf "$1" -C /opt/polybius --strip-components=1 --no-same-owner

FROM alpine:3.22
RUN apk add --no-cache bubblewrap ca-certificates git openssh-client tzdata \
	&& addgroup -S -g 10001 polybius \
	&& adduser -S -D -H -u 10001 -G polybius -h /data -s /bin/sh polybius \
	&& mkdir -p /data \
	&& chown polybius:polybius /data
COPY --from=unpack /opt/polybius /opt/polybius
ENV POLYBIUS_ADDR=0.0.0.0:3500 \
	POLYBIUS_DATA=/data \
	POLYBIUS_HOME=/data/.polybius \
	POLYBIUS_WEB=/opt/polybius/web \
	POLYBIUS_UPDATES=notify \
	HOME=/data
VOLUME /data
EXPOSE 3500
USER polybius
WORKDIR /data
ENTRYPOINT ["/opt/polybius/polybius"]
CMD ["serve"]
