#!/bin/sh
# Runs the renderer's live tests against the Chromium the image ships.
#
# The renderer (`crates/scout-core/src/tools/browser.rs`) tells its Chrome to
# keep a page's WebRTC in the proxy, to load nothing ahead of a page and to
# ask less of its maker, all by settings and switches, and a Chromium that
# does not know one of them ignores it in silence. The tests that say they
# hold are ignored by `cargo test`: they want a real Chrome. On a laptop
# they run against the laptop's. This builds them into an image beside the
# Chromium that production runs (the `render-check` stage of the Dockerfile)
# and runs them there.
#
# The sessions (`crates/scout-browser`) rest on a Chrome in the same way,
# and their tests run on a laptop against the laptop's too. They are run
# here after the renderer's, held as `deploy/k8s/browser.yaml` holds the
# browser pod: its user, no capability, no new privilege, a root that cannot
# be written, and the runtime's default seccomp profile, which is what
# decides whether a session's Chrome starts in the pod at all.
#
#   scripts/check-render-chromium.sh                  here, with docker
#   scripts/check-render-chromium.sh --on-node        on the node a deploy builds on
#   ... --sessions                                    the sessions' tests alone
#   ... --walled https://shop.example/a-page          then one render of a page
#                                                     behind a challenge, printed
#
# `--on-node` is where the answer counts: a laptop builds the image for its
# own processor and installs whatever Chromium Debian has that day, while
# the node builds on the layer it last installed Chromium into, for as long
# as its build cache keeps that layer. Which Chromium that is, is printed,
# and the pod's own beside it: when they differ, what was tested is what
# the next deploy would ship and not what is running. It sends `git archive
# HEAD`, as a deploy does, to a directory of its own, and needs SCOUT_SSH
# from the environment or `.env`. The build runs over the connection: if
# that drops, run it again, and cargo picks up where it stopped. The
# directory and the image's name are removed however it ends, short of a
# connection lost in the middle of the build, which can finish on the node
# after the tidying; the node's build cache keeps the layers, the tests'
# binary among them, until it is pruned.
set -eu
cd "$(dirname "$0")/.."

on_node=0
walled=
sessions_only=0
while [ $# -gt 0 ]; do
    case "$1" in
        --on-node) on_node=1 ;;
        --walled) walled="${2:?--walled wants an address}"; shift ;;
        --sessions) sessions_only=1 ;;
        *) echo "usage: $0 [--on-node] [--sessions] [--walled <url>]" >&2; exit 2 ;;
    esac
    shift
done

if [ "$on_node" -eq 1 ]; then
    # The address is quoted for the shell there, and an address has no quote
    # in it. Said before anything is sent.
    case "$walled" in *\'*) echo "that address has a quote in it" >&2; exit 2 ;; esac
    if [ -z "${SCOUT_SSH:-}" ] && [ -f .env ]; then
        SCOUT_SSH=$(sed -n 's/^SCOUT_SSH=//p' .env | head -1)
    fi
    : "${SCOUT_SSH:?set SCOUT_SSH to the node — in .env or the environment}"
    there=/opt/scout-render-check
    # The build says nothing for minutes; the connection is kept up through them.
    on_the_node() { ssh -o BatchMode=yes -o ServerAliveInterval=30 "$SCOUT_SSH" "$@"; }
    # Said and not failed on: what the tests found is what this ends with.
    tidy() {
        on_the_node "rm -rf $there; docker image rm scout-render-check >/dev/null 2>&1 || true" \
            || echo "could not tidy up on the node: $there and the image scout-render-check may be left there" >&2
    }
    trap tidy EXIT
    trap 'exit 130' INT TERM
    git archive HEAD | on_the_node "rm -rf $there && mkdir -p $there && tar -x -C $there"
    pod=$(on_the_node "kubectl -n scout exec deployment/scout -- chromium --version 2>/dev/null" | tr -d "'" || true)
    [ -n "$pod" ] || echo "(the pod could not be asked which Chromium it runs)"
    sessions=
    [ "$sessions_only" -eq 0 ] || sessions=--sessions
    on_the_node "cd $there && SCOUT_POD_CHROMIUM='$pod' sh scripts/check-render-chromium.sh $sessions ${walled:+--walled '$walled'}"
    exit 0
fi

image=scout-render-check
echo "==> Building the tests beside the image's Chromium"
docker build --quiet --target render-check -t "$image" . > /dev/null
chromium=$(docker run --rm "$image" chromium --version)
echo "$chromium, $(docker run --rm "$image" uname -m)"
if [ -n "${SCOUT_POD_CHROMIUM:-}" ]; then
    echo "the pod runs: $SCOUT_POD_CHROMIUM"
    [ "$chromium" = "$SCOUT_POD_CHROMIUM" ] || echo "NOT THE SAME: this is the Chromium the next deploy would ship, not the one running"
fi

# A link-local address on the container's own loopback, for the tests' pages
# to aim UDP at beside loopback and the container's private address. Giving
# it takes root and NET_ADMIN, inside the container and nowhere else; the
# tests then run as the image's user, as the bot does.
link_local=169.254.77.7
if [ "$sessions_only" -eq 0 ]; then
    echo "==> The renderer's live tests"
    docker run --rm --cap-add NET_ADMIN --user root "$image" sh -c "
        ip addr add $link_local/32 dev lo &&
        exec runuser -u scout -- env HOME=/home/scout SCOUT_PROBE_UDP_ADDRS=$link_local \
            scout-core-tests --ignored --nocapture --test-threads=1 tools::browser::live:: --skip renders_a_walled_page"
fi

# Held as the browser pod is. A Chrome that is not there fails each test
# that wanted one, where on a laptop it would be skipped. The one test
# skipped looks for the crate's own files beside it, and here there is
# only the binary.
echo "==> The sessions' tests, held as the pod holds a session"
# The home is one its user can write, as the pod's emptyDir is: a tmpfs
# over it is root's and mode 755 unless told otherwise, and on x86_64 a
# Chrome that cannot make its crash reports' directory there is gone
# before it answers ("chrome_crashpad_handler: --database is required",
# 62 tests of 190 on the node, 2026-12-06; arm64's started all the same).
held() {
    docker run --rm --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges --read-only \
        --tmpfs /tmp:exec,size=512m --tmpfs /home/scout:size=256m,mode=1777 --memory 1536m \
        -e HOME=/home/scout -e SCOUT_REQUIRE_CHROME=1 "$@"
}
if ! held "$image" scout-browser-tests --test-threads=4 --skip a_chrome_is_named_by_where_it_is; then
    # A Chrome's error output is thrown away unless it is asked for, and
    # "the browser went away" is all a test can say of one that never
    # started. The plainest test that starts one is run again, heard.
    echo "==> What a Chrome says for itself as it starts, held the same way"
    held -e SCOUT_CHROME_SAYS=1 "$image" scout-browser-tests --nocapture --exact \
        pipe::tests::chrome_answers_over_the_pipe_and_opens_no_port 2>&1 | head -n 120 || true
    exit 1
fi

if [ -n "$walled" ]; then
    echo "==> One page behind a challenge"
    docker run --rm -e SCOUT_PROBE_URL="$walled" "$image" \
        scout-core-tests --ignored --nocapture tools::browser::live::renders_a_walled_page
fi
