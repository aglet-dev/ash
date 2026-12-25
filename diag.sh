set -u
P=$PWD/probe.py
for round in 1 2 3; do
  echo "== round $round"
  python3 $P direct
  $NEW run --timeout 90s --detach-after off -- python3 $P forked-supervisor
  $OLD run --timeout 90s --detach-after off -- python3 $P executed-supervisor
  $NEW eval "const r = await ash.run(['python3', '$P', 'eval']); return r.stdout"
done
echo "== where it waits"
$NEW start probe -- python3 $P sampled
sleep 3
PID=$(pgrep -f "probe.py sampled" | tail -1)
if [ -n "$PID" ]; then
  ps -o pid,ppid,pgid,sess,stat,command -p $PID
  sample $PID 1 2>/dev/null | sed -n '/Call graph/,/Total number/p' | head -60
  sudo launchctl procinfo $PID 2>&1 | head -60
fi
$NEW wait probe --timeout 60s
$NEW end; $OLD end
