#!/usr/bin/env bash
# Runs the Kubernetes example in a cluster of its own made with kind: it starts
# the example with PostgreSQL and the fake provider in the cluster, sends
# requests through the Service, rolls the pods over to a second image tag while
# steady.py runs with one stream, tries an image that never becomes ready,
# takes over a change of the ConfigMap with `torii reload` in a pod, and
# removes everything it made, also when it fails. The cluster's access file
# lives in a temporary directory of its own; the operator's own kube config is
# never read or changed. It calls no real provider.
set -euo pipefail

if ! command -v kind >/dev/null 2>&1; then
    echo "test-kubernetes: kind is not installed" >&2
    exit 1
fi
if ! command -v kubectl >/dev/null 2>&1; then
    echo "test-kubernetes: kubectl is not installed" >&2
    exit 1
fi

cd "$(dirname "$0")/.."

cluster="torii-test-k8s-$$"
namespace="$cluster"
image="torii-k8s-test:$$"
next_image="torii-k8s-test-next:$$"
broken_image="torii-k8s-test-broken:$$"
work="$(mktemp -d)"
# The cluster's access file lives in the test's own directory, never in the
# operator's kube config.
export KUBECONFIG="$work/kubeconfig"
kubeconfig="$work/kubeconfig"
steady_pid=

fail() {
    echo "test-kubernetes: $*" >&2
    exit 1
}

diag() {
    echo "--- pods" >&2
    kube get pods -o wide >&2 2>/dev/null || true
    for app in torii db fake; do
        echo "--- $app logs" >&2
        kube logs -l "app=$app" --tail 20 >&2 2>/dev/null || true
    done
}

cleanup() {
    if [ -n "$steady_pid" ]; then
        kill "$steady_pid" 2>/dev/null || true
    fi
    kind delete cluster --name "$cluster" >/dev/null 2>&1 || true
    docker image rm -f "$image" "$next_image" "$broken_image" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

kube() {
    kubectl -n "$namespace" "$@"
}

# Waits at most secs for a command of the host to succeed, or for a shell
# condition to hold.
wait_until() {
    local secs=$1
    shift
    local deadline=$(($(date +%s) + secs))
    while ! "$@"; do
        if [ "$(date +%s)" -ge "$deadline" ]; then
            return 1
        fi
        sleep 0.2
    done
}

# The names of the ready pods of the example, one a line.
ready_pods() {
    kube get pods -l app=torii \
        -o jsonpath='{range .items[*]}{.metadata.name} {.status.containerStatuses[0].ready}{"\n"}{end}' |
        awk '$2 == "true" { print $1 }'
}

two_ready_pods() {
    [ "$(ready_pods | wc -l | tr -d '[:space:]')" = 2 ]
}

pod_image() {
    kube get pod "$1" -o jsonpath='{.spec.containers[0].image}'
}

pod_ip() {
    kube get pod "$1" -o jsonpath='{.status.podIP}'
}

pod_uid() {
    kube get pod "$1" -o jsonpath='{.metadata.uid}'
}

pod_restarts() {
    kube get pod "$1" -o jsonpath='{.status.containerStatuses[0].restartCount}'
}

# The status of one request sent from the client pod, where the Service's name
# resolves and the pods' addresses are reached. A request that could not be
# made, or was not answered within secs (60 when not given), is 0.
status() {
    local url=$1 method=$2 path=$3 key=$4 secs=${5:-60}
    kube exec -i client -- python3 - "$url" "$method" "$path" "$key" "$secs" <<'PY' || echo 0
import http.client, sys
from urllib.parse import urlsplit
url, method, path, key = sys.argv[1:5]
secs = float(sys.argv[5])
parts = urlsplit(url)
conn = http.client.HTTPConnection(parts.hostname, parts.port or 80, timeout=secs)
headers = {"authorization": "Bearer " + key}
body = None
if method == "POST":
    body = b"{}"
    headers["content-type"] = "application/json"
try:
    conn.request(method, path, body=body, headers=headers)
    reply = conn.getresponse()
    reply.read()
    print(reply.status)
except Exception as error:
    print("status: %s" % error, file=sys.stderr)
    print(0)
finally:
    conn.close()
PY
}

[ -f deploy/kubernetes/torii.yaml ] || fail "deploy/kubernetes/torii.yaml is missing"

echo "test-kubernetes: building the image"
docker build --quiet -t "$image" . >/dev/null || fail "cannot build the image"
docker tag "$image" "$next_image"
# An image that starts, never answers /readyz, and still ends promptly when
# the platform stops it.
cat > "$work/broken.Dockerfile" <<'DOCKER'
FROM alpine:3.22
CMD ["sh", "-c", "trap 'exit 0' TERM INT; while :; do sleep 1; done"]
DOCKER
docker build --quiet -t "$broken_image" - < "$work/broken.Dockerfile" >/dev/null ||
    fail "cannot build the broken image"

echo "test-kubernetes: creating the cluster"
kind create cluster --name "$cluster" --kubeconfig "$kubeconfig" --wait 120s >/dev/null ||
    fail "kind could not create the cluster"
kube create namespace "$namespace" >/dev/null || fail "cannot create the namespace of the example"
for loaded in "$image" "$next_image" "$broken_image"; do
    kind load docker-image "$loaded" --name "$cluster" >/dev/null ||
        fail "cannot load $loaded into the cluster"
done

# The example, with the waits shortened and the fake provider added, as the
# test can change its copy without touching the files of the repository.
mkdir -p "$work/example"
python3 - "$image" > "$work/example/torii.yaml" <<'PY' || fail "cannot prepare the example"
import sys
image = sys.argv[1]
text = open("deploy/kubernetes/torii.yaml").read()
marker = "  torii.toml: |\n"
head, rest = text.split(marker, 1)
block, tail, inside = [], [], True
for line in rest.splitlines(keepends=True):
    if inside and (not line.strip() or line.startswith("    ")):
        block.append(line)
    else:
        inside = False
        tail.append(line)
config = "".join(line[4:] if line.startswith("    ") else line for line in block)
config = config.replace("wait_secs = 10", "wait_secs = 2", 1)
config = (
    config.rstrip("\n")
    + '\n\n[providers.fake]\nbase_url = "http://fake:8800"\nallow_insecure_http = true\n'
    # Reached by the client, but not one of the ports the example opens.
    + '\n[providers.closed]\nbase_url = "http://fake:8801"\nallow_insecure_http = true\n'
)
indented = "".join(
    "    " + line if line.strip() else line for line in config.splitlines(keepends=True)
)
out = head + marker + indented + "".join(tail)
out = out.replace("          image: torii:0.3.0", "          image: " + image)
# The database of this test speaks no TLS; the example itself asks for it.
probe = "          readinessProbe:\n"
if out.count(probe) != 1:
    sys.exit("the example has not one readinessProbe")
plaintext = """\
            - name: TORII_DATABASE_ALLOW_PLAINTEXT
              value: "true"
"""
out = out.replace(probe, plaintext + probe)
# The fake provider is not on the port that providers are on.
https = """\
    - to:
        - ipBlock:
"""
if out.count(https) != 1:
    sys.exit("the example has not one rule for the providers")
out = out.replace(https, "    - ports:\n        - port: 8800\n" + https)
sys.stdout.write(out)
PY

# PostgreSQL, the fake provider and the client that sends requests, all inside
# the cluster, as they are in a deployment's own network.
cat > "$work/deps.yaml" <<'YAML'
apiVersion: v1
kind: Pod
metadata:
  name: db
  labels:
    app: db
spec:
  containers:
    - name: db
      image: postgres:17-alpine
      env:
        - name: POSTGRES_USER
          value: torii
        - name: POSTGRES_DB
          value: torii
        # The database of this test is reached only inside its cluster and
        # speaks no TLS. The example itself needs a server with TLS.
        - name: POSTGRES_HOST_AUTH_METHOD
          value: trust
      ports:
        - containerPort: 5432
      readinessProbe:
        exec:
          command: ["pg_isready", "-U", "torii", "-d", "torii"]
        periodSeconds: 1
---
apiVersion: v1
kind: Service
metadata:
  name: db
spec:
  selector:
    app: db
  ports:
    - port: 5432
      targetPort: 5432
---
apiVersion: v1
kind: Pod
metadata:
  name: fake
  labels:
    app: fake
spec:
  containers:
    - name: fake
      image: python:3-alpine
      command: ["python3", "/examples/provider.py"]
      env:
        - name: PORT
          value: "8800"
      ports:
        - containerPort: 8800
      readinessProbe:
        tcpSocket:
          port: 8800
        periodSeconds: 1
      volumeMounts:
        - name: examples
          mountPath: /examples
          readOnly: true
    - name: closed
      image: python:3-alpine
      command: ["python3", "/examples/provider.py"]
      env:
        - name: PORT
          value: "8801"
      readinessProbe:
        tcpSocket:
          port: 8801
        periodSeconds: 1
      volumeMounts:
        - name: examples
          mountPath: /examples
          readOnly: true
  volumes:
    - name: examples
      configMap:
        name: examples
---
apiVersion: v1
kind: Service
metadata:
  name: fake
spec:
  selector:
    app: fake
  ports:
    - name: open
      port: 8800
      targetPort: 8800
    - name: closed
      port: 8801
      targetPort: 8801
---
apiVersion: v1
kind: Pod
metadata:
  name: client
  labels:
    app: client
spec:
  containers:
    - name: client
      image: python:3-alpine
      command: ["sleep", "100000"]
      volumeMounts:
        - name: examples
          mountPath: /examples
          readOnly: true
  volumes:
    - name: examples
      configMap:
        name: examples
YAML

echo "test-kubernetes: starting the database, the fake provider and the example"
kube create configmap examples \
    --from-file=provider.py=scripts/examples/provider.py \
    --from-file=steady.py=scripts/examples/steady.py >/dev/null ||
    fail "cannot create the ConfigMap of the example scripts"
kube apply -f "$work/deps.yaml" >/dev/null || fail "cannot start the cluster's dependencies"
kube wait --for=condition=Ready pod/db pod/fake pod/client --timeout=180s >/dev/null || {
    diag
    fail "the database, the fake provider or the client did not become ready"
}

# The Secret the operator makes: the master key and the database address, and
# no secret in the example's files.
(umask 077; docker run --rm "$image" master-key new > "$work/master-key") ||
    fail "cannot make the master key"
printf '%s\n' 'postgres://torii@db:5432/torii?sslmode=disable' > "$work/database-url"
kube create secret generic torii \
    --from-file=master-key="$work/master-key" \
    --from-file=database-url="$work/database-url" >/dev/null ||
    fail "cannot create the Secret torii"

kube apply -f "$work/example/torii.yaml" >/dev/null || fail "cannot apply the example"
kube rollout status deployment/torii --timeout=180s >/dev/null || {
    diag
    fail "the pods of the example did not become ready"
}
wait_until 60 two_ready_pods || fail "the example does not have 2 ready pods"
for pod in $(ready_pods); do
    [ "$(pod_image "$pod")" = "$image" ] ||
        fail "$pod runs $(pod_image "$pod"), not $image"
done

pod=$(ready_pods | head -n 1)
printf 'sk-steady\n' | kube exec -i "$pod" -- torii account add fake steady >/dev/null ||
    fail "cannot add the account of the fake provider"
key=$(kube exec "$pod" -- torii key create kubernetes-test) ||
    fail "cannot create a gateway key"
[ -n "$key" ] || fail "torii key create printed no key"

# --- AC-1: both pods ready, a request through the Service answered 200 -----

# The Service needs a moment to have its endpoints and the node to program its
# rules, so the request is repeated until it is answered. Each try is short: a
# connection that was begun before the rules were there may never be answered.
service_answered() {
    [ "$(status "http://torii:8060" POST /p/fake/v1/models "$key" 5)" = 200 ]
}
wait_until 60 service_answered || {
    diag
    fail "the Service did not answer 200"
}
echo "test-kubernetes: both pods are ready and the Service answered 200"

# --- a pod holds no token of the cluster, and reaches only what it needs ----

for pod in $(ready_pods); do
    volumes=$(kube get pod "$pod" -o jsonpath='{.spec.volumes[*].name}')
    case "$volumes" in
    *kube-api-access*) fail "$pod holds a token for the cluster's API" ;;
    esac
done
printf 'sk-closed\n' | kube exec -i "$pod" -- torii account add closed steady >/dev/null ||
    fail "cannot add the account of the closed provider"
code=$(status "http://fake:8801" POST /v1/models none)
[ "$code" = 200 ] || fail "the closed port was answered $code to the client, not 200"
code=$(status "http://torii:8060" POST /p/closed/v1/models "$key")
[ "$code" = 502 ] || fail "torii was answered on a port that its network policy closes: $code"
echo "test-kubernetes: the pods hold no token and reach no port that is not open to them"

# --- AC-2 and AC-3: a rolling update to a second tag while steady.py runs ---

log="$work/steady.log"
kube exec client -- python3 /examples/steady.py --url http://torii:8060 \
    --key "$key" --provider fake --seconds 300 --stream-seconds 15 --stop-file /tmp/replaced > "$log" 2>&1 &
steady_pid=$!
stream_began() {
    grep -q '^stream began ' "$log"
}
wait_until 15 stream_began || {
    cat "$log" >&2
    fail "the long stream did not begin"
}
kill -0 "$steady_pid" 2>/dev/null || {
    cat "$log" >&2
    fail "steady.py stopped before the rolling update began"
}
begin=$(python3 -c 'import time; print("%.3f" % time.time())')
kube set image deployment/torii torii="$next_image" >/dev/null ||
    fail "cannot update the Deployment to the next image"
kube rollout status deployment/torii --timeout=180s >/dev/null || {
    diag
    fail "the rolling update to the next image did not complete"
}
wait_until 60 two_ready_pods || fail "the Deployment does not have 2 ready pods after the rolling update"
kube exec client -- touch /tmp/replaced || fail "cannot tell steady.py that the update is over"
steady_rc=0
wait "$steady_pid" || steady_rc=$?
steady_pid=
for pod in $(ready_pods); do
    [ "$(pod_image "$pod")" = "$next_image" ] ||
        fail "$pod runs $(pod_image "$pod"), not $next_image"
done
[ "$steady_rc" = 0 ] || {
    cat "$log" >&2
    fail "steady.py saw a request refused or a stream cut"
}
grep -q 'requests answered 200' "$log" || {
    cat "$log" >&2
    fail "steady.py sent no steady requests"
}
grep -q 'stream of .* chunks arrived whole' "$log" || {
    cat "$log" >&2
    fail "the long stream did not arrive whole"
}
awk -v began="$(awk '/^stream began / { print $3; exit }' "$log")" \
    -v before="$begin" 'BEGIN { exit !(began + 0 < before + 0) }' ||
    fail "the long stream did not begin before the rolling update"
echo "test-kubernetes: requests stayed 200 and the stream arrived whole over the rolling update"

# --- AC-4: an image that never becomes ready leaves both old pods answering -

old_pods="$(ready_pods | sort | tr '\n' ' ')"
[ "$(ready_pods | wc -l | tr -d '[:space:]')" = 2 ] ||
    fail "the example does not have 2 ready pods before the broken image"
kube set image deployment/torii torii="$broken_image" >/dev/null ||
    fail "cannot update the Deployment to the image that never becomes ready"
# The pod of the new image appears and never becomes ready.
broken_pod_seen() {
    kube get pods -l app=torii \
        -o jsonpath='{range .items[*]}{.spec.containers[0].image} {.status.containerStatuses[0].ready}{"\n"}{end}' |
        awk -v image="$broken_image" '$1 == image && $2 == "false" { found = 1 } END { exit !found }'
}
wait_until 60 broken_pod_seen || {
    diag
    fail "the pod of the image that never becomes ready did not appear"
}
if kube rollout status deployment/torii --timeout=5s >/dev/null 2>&1; then
    fail "the rollout of the image that never becomes ready completed"
fi
# Both old pods are still there and still answer, directly and through the
# Service.
[ "$(ready_pods | sort | tr '\n' ' ')" = "$old_pods" ] ||
    fail "the old pods changed: $old_pods -> $(ready_pods | sort | tr '\n' ' ')"
for pod in $old_pods; do
    ip=$(pod_ip "$pod")
    [ -n "$ip" ] || fail "the old pod $pod has no address"
    code=$(status "http://$ip:8060" POST /p/fake/v1/models "$key")
    [ "$code" = 200 ] ||
        fail "the old pod $pod was answered $code after the update to the image that never becomes ready"
done
code=$(status "http://torii:8060" POST /p/fake/v1/models "$key")
[ "$code" = 200 ] ||
    fail "the Service was answered $code after the update to the image that never becomes ready"
echo "test-kubernetes: both old pods still answer after an update to an image that never becomes ready"

# Put the image that was there back.
kube set image deployment/torii torii="$next_image" >/dev/null ||
    fail "cannot put the old image back"
kube rollout status deployment/torii --timeout=180s >/dev/null || {
    diag
    fail "the Deployment did not come back to the old image"
}
wait_until 60 two_ready_pods || fail "the Deployment does not have 2 ready pods again"

# --- AC-5: a change of the ConfigMap is taken over by torii reload in a pod,
# without a restart ---------------------------------------------------------

pod=$(ready_pods | head -n 1)
[ -n "$pod" ] || fail "no ready pod to reload"
uid_before=$(pod_uid "$pod")
restarts_before=$(pod_restarts "$pod")
pods_before=$(ready_pods | sort | tr '\n' ' ')
config=$(kube get configmap torii -o jsonpath='{.data.torii\.toml}')
[ -n "$config" ] || fail "the ConfigMap holds no torii.toml"
updated="$work/torii-reload.toml"
printf '%s\n[providers.reloaded]\nbase_url = "http://192.0.2.14:8800/reloaded"\nallow_insecure_http = true\n' \
    "$config" > "$updated"
kube create configmap torii --from-file=torii.toml="$updated" --dry-run=client -o yaml |
    kube apply -f - >/dev/null || fail "cannot change the ConfigMap"
# The kubelet takes a moment to put the new ConfigMap into the pod; until then
# torii reload says nothing changed.
reload_deadline=$(($(date +%s) + 120))
while :; do
    out=$(kube exec "$pod" -- torii reload 2>&1) || out=""
    printf '%s\n' "$out" > "$work/reload.log"
    if printf '%s' "$out" | grep -q '^added: reloaded$'; then
        break
    fi
    if [ "$(date +%s)" -ge "$reload_deadline" ]; then
        cat "$work/reload.log" >&2
        diag
        fail "torii reload did not take over the ConfigMap change in $pod"
    fi
    sleep 1
done
# No restart: the same pod, with the same container and the same restart count.
[ "$(pod_uid "$pod")" = "$uid_before" ] || fail "the pod was replaced during the reload"
[ "$(pod_restarts "$pod")" = "$restarts_before" ] ||
    fail "the pod restarted during the reload"
[ "$(ready_pods | sort | tr '\n' ' ')" = "$pods_before" ] ||
    fail "the pods changed during the reload"
code=$(status "http://torii:8060" POST /p/fake/v1/models "$key")
[ "$code" = 200 ] || fail "the Service was answered $code after the reload"
echo "test-kubernetes: torii reload took over the ConfigMap change in a pod, without a restart"

echo "test-kubernetes: all checks passed"
