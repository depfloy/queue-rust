# Sourced by inside.sh: the depfloy:queue-failed checks (Q-* in FAILURE-MODES.md).
# shellcheck shell=bash

F_ALL="$T/failed-all.jsonl"; : >"$F_ALL"     # every stdout line of the command
F_LIST="$T/failed-list.jsonl"; : >"$F_LIST"  # the lines printed by list
OUT="$T/f.out"; ERR="$T/f.err"; RC=0
RAN="$T/failed.ran"; DB=storage/app/database.sqlite
FENV=(TZ=Asia/Tokyo "E2E_RAN_LOG=$RAN")

fapp() { env "${FENV[@]}" timeout 120 "$BIN" "$@" </dev/null; }
fq() { # runs the command: output in $OUT, status in $RC
  fapp depfloy:queue-failed "$@" >"$OUT" 2>"$ERR"; RC=$?
  cat "$OUT" >>"$F_ALL"
  if [[ "${1:-}" == list ]]; then cat "$OUT" >>"$F_LIST"; fi
}
jqt() { jq -e "$@" "$OUT" >/dev/null 2>&1 || { log "    rc=$RC out=$(cut -c1-500 "$OUT") err=$(head -c 300 "$ERR") wanted: ${*: -1}"; return 1; }; }
fdispatch() { fapp e2e:dispatch "$@" >>"$T/dispatch.out" 2>&1 || fail Q0 "e2e:dispatch $*"; }
fwork() { fapp queue:work "$1" --queue "$2" --stop-when-empty >>"$T/failed-worker.out" 2>&1; }
row() { fapp depfloy:queue-failed list --job="$J$1" 2>/dev/null | jq -r '.jobs[0].id // empty'; }
ran() { grep -cx "$1" "$RAN" 2>/dev/null; }
size() { fapp depfloy:queue-stats --once --queues="$1" 2>/dev/null | jq -r --arg c "${1%%:*}" --arg q "${1#*:}" '.queues[]|select(.connection==$c and .queue==$q)|.pending'; }
is() { [[ "$1" == "$2" ]] || { log "    got '$1', want '$2'"; return 1; }; }
fix() { touch storage/e2e-fixed; }
unfix() { rm -f storage/e2e-fixed "$RAN"; }
flush() { fapp queue:flush >/dev/null 2>&1; }

filters() {
  fq list --job="${J}Fixable"; jqt '(.jobs|length)==3' || return 1
  fq list --job "${J}Fixable"; jqt '(.jobs|length)==3' || return 1
  fq list --job="${J}Fix"; jqt '.jobs==[] and .next==null' || return 1
  fq list --job="$(echo "${J}Fixable" | tr '[:upper:]' '[:lower:]')"; jqt '.jobs==[]' || return 1
  fq list --job=SECRET-PAYLOAD-MARKER; jqt '.jobs==[]' || return 1
  fq list --queue=reports; jqt '(.jobs|length)==4' || return 1
  fq list --connection=database; jqt '(.jobs|length)==3' || return 1
  fq list --connection=none; jqt '.jobs==[]' || return 1
  fq list --since=$((Q_T1 + 1)); jqt '.jobs==[]' || return 1
  fq list --until=$((Q_T0 - 1)); jqt '.jobs==[]' || return 1
  fq list --since="$Q_NEW" --until="$Q_NEW" --job="${J}Big"; jqt '(.jobs|length)==1' || return 1
  fq list --job="${J}Fixable" --queue=reports --connection=redis --since="$Q_T0" --until="$Q_T1" --limit=2; jqt '(.jobs|length)==2 and .next!=null' || return 1
  fq list --job="${J}Fixable" --queue=reports --limit=2 --before="$(jq -r .next "$OUT")"; jqt '(.jobs|length)==1 and .next==null'
}

q_core() { # <database name for the descriptions>
local db="$1"
log ""
unfix; flush
fq list
expect Q1 "[$db] empty store: supported, no jobs, next null" jqt '.=={"v":1,"type":"failed_jobs","supported":true,"jobs":[],"next":null}'
Q_T0=$(date +%s)
fdispatch fixable --count 3 --connection redis --queue reports
fdispatch fixable-two --connection redis --queue reports
fwork redis reports
fdispatch fails --count 2 --connection database --queue fails
fdispatch big --connection database --queue fails
fwork database fails
Q_T1=$(date +%s)
fq list
J=$(jq -r '.jobs[0].job' "$OUT"); J=${J%E2eBig}E2e
log "    list line: $(cut -c1-420 "$OUT")"
expect Q1 "[$db] seven failures newest first, on their own connection and queue" jqt --arg j "$J" '[.jobs[]|[(.job|ltrimstr($j)),.connection,.queue]]==
  [["Big","database","fails"],["AlwaysFails","database","fails"],["AlwaysFails","database","fails"],["FixableTwo","redis","reports"],["Fixable","redis","reports"],["Fixable","redis","reports"],["Fixable","redis","reports"]] and .next==null'
expect Q1 "[$db] one line, exit 0" test "$RC/$(lines "$OUT")" = 0/1
expect Q1 "[$db] failed_at in the test's window, exception null" jqt --argjson a "$Q_T0" --argjson b "$Q_T1" 'all(.jobs[]; .failed_at>=$a and .failed_at<=$b and .exception==null)'
Q_NEW=$(jq '.jobs[0].failed_at' "$OUT")

expect Q2 "[$db] job (exact, case kept), queue, connection, since, until (inclusive), all together with paging" filters

ids="$T/failed-ids"
fq list --limit=3; cursor=$(jq -r .next "$OUT"); jq -r '.jobs[].id' "$OUT" >"$ids"
fq forget "$(tail -1 "$ids")"
expect Q3 "[$db] forget one id" jqt '.=={"v":1,"type":"result","action":"forget","done":1,"missing":[],"failed":[]}'
fdispatch fixable-two --connection redis --queue late; fwork redis late
page=1
while [[ "$cursor" != null && $page -lt 10 ]]; do
  fq list --limit=3 --before="$cursor"; cursor=$(jq -r .next "$OUT"); jq -r '.jobs[].id' "$OUT" >>"$ids"; page=$((page + 1))
done
expect Q3 "[$db] all 7 once over 3 pages, although a job was added and one deleted meanwhile" is "$(lines "$ids")/$(sort -u "$ids" | grep -c .)/$page" 7/7/3

qid=$(row FixableTwo)
fq show "$qid"
expect Q4 "[$db] show: full message, trace null, no payload key" jqt --arg i "$qid" '.type=="failed_job" and .job.id==$i and .job.message=="boom: SECRET-ERROR-MARKER SECRET-PAYLOAD-MARKER" and .job.trace==null and (.job|has("payload")|not)'
fq show "$qid" --payload
expect Q4 "[$db] show --payload prints the stored payload" jqt '.job.payload|fromjson|.data|tostring|contains("SECRET-PAYLOAD-MARKER")'
fq show --payload "$(row Big)"
expect Q4 "[$db] message <= 4096 and payload <= 65536 bytes, cut on a character" jqt '(.job.message|utf8bytelength) as $m | (.job.payload|utf8bytelength) as $p | $m<=4096 and $m>=4093 and $p<=65536 and $p>=65533 and (.job.message+.job.payload|contains("\ufffd")|not)'
fq show no-such-id
expect Q4 "[$db] unknown id: not found" jqt '.=={"v":1,"type":"error","error":"not found"}'
expect Q4 "[$db] unknown id: exit 1 (got $RC)" test "$RC" -eq 1

fix
fq retry "$qid" no-such-id "$qid"
expect Q5 "[$db] retry: one queued, unknown id in missing, repeated id once" jqt '.=={"v":1,"type":"result","action":"retry","done":1,"missing":["no-such-id"],"failed":[]}'
expect Q5 "[$db] one stdout line, exit 0" test "$RC/$(lines "$OUT")" = 0/1
expect Q5 "[$db] the job is back on redis:late, once" is "$(size redis:late)" 1
fq show "$qid"; expect Q5 "[$db] its record is deleted" jqt '.error=="not found"'
fwork redis late
expect Q5 "[$db] and it succeeds" is "$(ran fixable-two)" 1
fq retry --job="${J}Fixable"
expect Q5 "[$db] retry --job takes exactly its three jobs, no more key" jqt '.done==3 and .missing==[] and .failed==[] and (has("more")|not)'
fwork redis reports
expect Q5 "[$db] all three succeed" is "$(ran fixable)" 3
fq forget --job="${J}Big"; expect Q5 "[$db] forget --job" jqt '.action=="forget" and .done==1'
fq forget no-such-id; expect Q5 "[$db] forget: unknown id in missing" jqt '.done==0 and .missing==["no-such-id"]'
fapp queue:retry "$(row FixableTwo)" >"$T/qr.out" 2>&1; expect Q5 "[$db] queue:retry accepts the listed id" test $? -eq 0
fwork redis reports
# A worker is running while a still broken job is retried: it fails again under the same id.
unfix; fdispatch fixable --connection redis --queue again; fwork redis again; qid=$(row Fixable)
env "${FENV[@]}" "$BIN" queue:work redis --queue again --sleep 1 </dev/null >"$T/again.out" 2>&1 & again_pid=$!
sleep 1; fq retry "$qid"
expect Q5 "[$db] retry while a worker fails it again at once: done, not failed" jqt '.done==1 and .failed==[]'
sleep 3; kill -TERM "$again_pid"; wait "$again_pid" 2>/dev/null
flush
}

q_core sqlite

fdispatch fixable --count 5 --connection redis --queue kept; fwork redis kept
fq list; mapfile -t k < <(jq -r '.jobs[].id' "$OUT")
sqlite3 "$DB" "update failed_jobs set connection='sync' where job_id='${k[0]}'; update failed_jobs set connection='gone' where job_id='${k[1]}';
  update failed_jobs set payload='not json' where job_id='${k[2]}'; update failed_jobs set payload=replace(payload,'\"dispatched_at\"','\"x\"') where job_id='${k[3]}';"
fq retry "${k[@]}"
expect Q6 "sync, undefined connection, unreadable payloads: in failed; the good one is queued" jqt --arg a "${k[0]}" --arg b "${k[1]}" --arg c "${k[2]}" --arg d "${k[3]}" '.done==1 and .missing==[] and .failed==[
  {id:$a,error:"connection keeps no jobs"},{id:$b,error:"connection is not configured"},{id:$c,error:"payload cannot be read"},{id:$d,error:"queue:retry did not queue it"}]'
fq list; expect Q6 "their records are kept; an unreadable payload lists job null" jqt --arg c "${k[2]}" '(.jobs|length)==4 and (.jobs[]|select(.id==$c)|.job==null)'
flush; fwork redis kept; flush
fdispatch fixable --connection redis --queue kept; fwork redis kept; qid=$(row Fixable)
FENV+=(REDIS_URL=redis://redis:6390); fq retry "$qid"; FENV=(TZ=Asia/Tokyo "E2E_RAN_LOG=$RAN")
expect Q6 "Redis unreachable: in failed" jqt --arg i "$qid" '.done==0 and .failed==[{id:$i,error:"queue:retry did not queue it"}]'
fq show "$qid"; expect Q6 "Redis unreachable: record kept" jqt --arg i "$qid" '.job.id==$i'

bad_arguments() {
  local line n; fq list; n=$(jq '.jobs|length' "$OUT"); [[ $n -gt 0 ]] || return 1
  while read -r line; do
    eval "set -- $line"
    fq "$@"
    [[ $RC -eq 1 && "$(cat "$OUT")" == '{"v":1,"type":"error","error":"invalid arguments"}' ]] || { log "    '$line': rc=$RC $(cat "$OUT" "$ERR")"; return 1; }
  done <<ARGS

purge
list extra
list --limit=0
list --limit=201
list --limit=x
list --limit
list --since=x
list --until=-5
list --before=garbage
list --payload
list --nope
show
show a b
show a --job=x
retry
forget
retry --job=
retry --job
forget --job=
forget $qid --job=x
retry $qid --queue=default
forget ''
ARGS
  fq retry all; jqt '.done==0 and .missing==["all"]' || return 1
  fq forget all; jqt '.done==0 and .missing==["all"]' || return 1
  fq list --limit=200 --job= --queue= --connection= --before= --no-interaction; jqt "(.jobs|length)==$n"
}
expect Q7 "23 wrong calls: JSON invalid arguments, exit 1; 'all' is an unknown id; nothing removed" bad_arguments

multiply() { # <db> <copies> <extra payload bytes>
  sqlite3 "$1" "with recursive n(i) as (select 1 union all select i+1 from n where i<$2)
    insert into failed_jobs(job_id,connection,queue,payload,error,failed_at)
    select printf('00000000-0000-7000-8000-%012d',i), connection, queue,
      replace(substr(payload,1,length(payload)-1),job_id,printf('00000000-0000-7000-8000-%012d',i))||',\"pad\":\"'||hex(zeroblob($3/2))||'\"}', error, failed_at
    from n, (select * from failed_jobs order by id limit 1);"
}
bulk() {
  multiply "$DB" 1000 0
  fq retry --job="${J}Fixable"; jqt '.done==1000 and .more==true and .failed==[]' || return 1
  is "$(size redis:kept)" 1000 || return 1
  fq list; jqt '(.jobs|length)==1 and (.jobs[0].id|endswith("1000"))' || return 1
  fq retry --job="${J}Fixable"; jqt '.done==1 and (has("more")|not)'
}
expect Q8 "1,001 jobs: 1000 with more:true (oldest first), then 1 without" bulk
fix; fwork redis kept; unfix
fdispatch fixable --connection redis --queue kept; fwork redis kept
sqlite3 "$DB" ".backup '$T/big.sqlite'"; multiply "$T/big.sqlite" 20000 20000
large() {
  local peak
  measured() {
    peak=$(env "${FENV[@]}" python3 -c 'import resource,subprocess,sys
subprocess.run(sys.argv[2:],stdout=open(sys.argv[1],"wb"),stdin=subprocess.DEVNULL)
print(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss//1024)' "$OUT" "$BIN" depfloy:queue-failed "$@")
    cat "$OUT" >>"$F_ALL"; log "    $*: peak ${peak} MB"; [[ $peak -lt 150 ]]
  }
  FENV+=("DATABASE_URL=sqlite://$T/big.sqlite")
  measured list --limit=200 && jqt '(.jobs|length)==200 and .next!=null' || return 1
  measured list --limit=200 --job=nothing && jqt '.jobs==[]' || return 1
  measured forget --job="${J}Fixable" && jqt '.done==1000 and .more==true'
}
expect Q8 "20,000 rows, $(du -m "$T/big.sqlite" | cut -f1) MB: list, filter without match, bulk forget under 150 MB" large
FENV=(TZ=Asia/Tokyo "E2E_RAN_LOG=$RAN"); rm -f "$T"/big.sqlite*; flush

FENV+=(E2E_DISCARD=1)
fq list; expect Q10 "discarded: supported false, not kept, exit 0" jqt '.=={"v":1,"type":"failed_jobs","supported":false,"reason":"not kept","jobs":[],"next":null}'
fq show x; expect Q10 "discarded: show not found" jqt '.error=="not found"'
fq retry x; expect Q10 "discarded: id is missing" jqt '.done==0 and .missing==["x"]'
down() {
  FENV=(TZ=Asia/Tokyo DB_QUEUE_FAILED_TABLE=missing_table); fq list; jqt '.reason=="store unavailable" and .supported==false and .jobs==[]' || return 1
  head -c 8192 /dev/urandom >"$T/PATH-MARKER.sqlite"; : >"$T/down.err"
  FENV=(TZ=Asia/Tokyo "DATABASE_URL=sqlite://$T/PATH-MARKER.sqlite"); fq list; jqt '.reason=="store unavailable"' || return 1; [[ $RC -eq 0 ]] || return 1
  cat "$OUT" "$ERR" >>"$T/down.err"
  local a; for a in "show x" "retry x" "forget x" "retry --job=x"; do
    # shellcheck disable=SC2086
    fq $a; cat "$OUT" "$ERR" >>"$T/down.err"; [[ $RC -eq 1 ]] && jqt '.error=="store unavailable"' || return 1
  done
  log "    stderr sample: $(tail -1 "$ERR")"
  ! grep -q PATH-MARKER "$T/down.err"
}
expect Q10 "missing table / corrupt database: store unavailable, exit codes, no path in the output" down
unfix; flush

# The same on the other databases (containers of this run, started by run.sh).
for engine in ${DATABASES:-}; do
  case "$engine" in
    postgres) url=postgres://postgres:e2e@postgres:5432/e2e ;;
    mysql) url=mysql://root:e2e@mysql:3306/e2e ;;
  esac
  FENV=(TZ=Asia/Tokyo "E2E_RAN_LOG=$RAN" "DB_CONNECTION=$engine" "DATABASE_URL=$url"); up=1
  for _ in $(seq 1 90); do fapp migrate >"$T/migrate-$engine.out" 2>&1 && { up=0; break; }; sleep 1; done
  expect Q-q "$engine container migrated" test $up -eq 0
  [[ $up -eq 0 ]] && q_core "$engine"
done
FENV=(TZ=Asia/Tokyo "E2E_RAN_LOG=$RAN")

expect Q9 "$(lines "$F_LIST") list lines: no payload marker, no error text" no_text 'SECRET-|boom' "$F_LIST"
check schema Q9 "$F_ALL" failed
log ""
