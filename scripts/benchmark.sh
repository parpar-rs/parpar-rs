#!/bin/bash
# parpar-rs benchmark harness - measures create/verify/repair/scan against
# par2cmdline-turbo (when present) and prints machine-readable results.
#
# usage:
#   PARPAR=/path/to/parpar PAR2=/path/to/par2 [TURBO=/path/to/turbo-par2] \
#     WORKDIR=/tmp/bench TAG=myhost ./benchmark.sh
#
# methodology:
#   - dataset lives on tmpfs (set WORKDIR accordingly) to eliminate disk noise
#   - median-of-3 wall-clock per measurement, state reset before every run
#     (creation outputs deleted, damaged files re-damaged) so all three runs
#     measure the same work
#   - cpu time captured once per operation via /usr/bin/time -v so both
#     wall-clock performance AND total cpu cost are visible
#   - output lines: RESULT|tag|label|value|unit
set -u
TAG=${TAG:-host}
B=${WORKDIR:-/tmp/bench}
D=$B/data-$TAG
PP=${PARPAR:-$B/bin/parpar}
PP2=${PAR2:-$B/bin/par2}
TURBO=${TURBO:-$B/bin/turbo-par2}
[ -x "$TURBO" ] || TURBO=""
mkdir -p "$D"
cd "$D" || exit 1

report() { echo "RESULT|$TAG|$1|$2|$3"; }

mkdata() {
  if [ ! -f single.bin ]; then
    echo "building dataset (2GB single + 20x100MB multi)..." >&2
    mkdir -p multi
    dd if=/dev/urandom of=single.bin bs=1M count=2048 status=none
    for i in $(seq 1 20); do
      dd if=/dev/urandom of="multi/file$i.bin" bs=1M count=100 status=none
    done
  fi
}

# timeit <label> <setup-cmd> <cmd...> : median-of-3 wall ms; setup runs before EACH run
timeit() {
  local label="$1" setup="$2"; shift 2
  local times=""
  for run in 1 2 3; do
    eval "$setup" >/dev/null 2>&1
    local start=$(date +%s%N)
    "$@" >/dev/null 2>&1
    local end=$(date +%s%N)
    times="$times $(( (end-start)/1000000 ))"
    sleep 0.2
  done
  eval "$setup" >/dev/null 2>&1
  local med=$(echo $times | tr ' ' '\n' | sort -n | sed -n 2p)
  report "$label" "$med" "ms"
  echo "  $label: $med ms (runs:$times)" >&2
}

# timecpu <label> <setup-cmd> <cmd...> : single run capturing wall + cpu seconds
timecpu() {
  local label="$1" setup="$2"; shift 2
  eval "$setup" >/dev/null 2>&1
  local out=$(/usr/bin/time -v "$@" 2>&1 >/dev/null)
  local wall=$(echo "$out" | grep 'wall clock' | sed 's/.*): //' | awk -F: '{if(NF==2)printf "%.2f",$1*60+$2; else printf "%.2f",$NF}')
  local user=$(echo "$out" | grep 'User time' | grep -oE '[0-9.]+$')
  local sys=$(echo "$out" | grep 'System time' | grep -oE '[0-9.]+$')
  local cpu=$(echo "$user $sys" | awk '{printf "%.2f", $1+$2}')
  report "$label-wall" "$wall" "s"
  report "$label-cpu" "$cpu" "s"
  echo "  $label: wall=${wall}s cpu=${cpu}s" >&2
}

mkdata
echo "=== dataset ready" >&2
FILES="file1.bin file2.bin file3.bin file4.bin file5.bin file6.bin file7.bin file8.bin file9.bin file10.bin file11.bin file12.bin file13.bin file14.bin file15.bin file16.bin file17.bin file18.bin file19.bin file20.bin"

# ================= CREATE =================
echo "--- create" >&2
rm -rf cmulti && mkdir cmulti && cd cmulti
cp ../multi/*.bin .
timecpu "create-multi-r10-parpar" "rm -f *.par2" $PP -s1M -r10% -o set -- $FILES
timeit "create-multi-r10-parpar" "rm -f *.par2" $PP -s1M -r10% -o set -- $FILES
if [ -n "$TURBO" ]; then
  timecpu "create-multi-r10-turbo" "rm -f *.par2" $TURBO c -s1048576 -r10 -q -q -- turbo.par2 $FILES
  timeit "create-multi-r10-turbo" "rm -f *.par2" $TURBO c -s1048576 -r10 -q -q -- turbo.par2 $FILES
fi
cd ..
rm -rf cmulti

rm -rf csingle && mkdir csingle && cd csingle
cp ../single.bin .
for r in 0 10 50; do
  timecpu "create-single-r$r-parpar" "rm -f *.par2" $PP -s1M -r$r% -o set -- single.bin
  timeit "create-single-r$r-parpar" "rm -f *.par2" $PP -s1M -r$r% -o set -- single.bin
done
if [ -n "$TURBO" ]; then
  timecpu "create-single-r10-turbo" "rm -f *.par2" $TURBO c -s1048576 -r10 -q -q -- turbo.par2 single.bin
  timeit "create-single-r10-turbo" "rm -f *.par2" $TURBO c -s1048576 -r10 -q -q -- turbo.par2 single.bin
fi
rm -f *.par2
$PP -s1M -r10% -o single -- single.bin >/dev/null 2>&1
cd ..

# ================= VERIFY =================
echo "--- verify" >&2
cd csingle
timecpu "verify-single-parallel-parpar" "true" $PP2 v single.par2
timeit "verify-single-parallel-parpar" "true" $PP2 v single.par2
for t in 1 4 16; do
  timeit "verify-single-t$t-parpar" "true" $PP2 v -t$t single.par2
done
if [ -n "$TURBO" ]; then
  timecpu "verify-single-turbo" "true" $TURBO v -q -q single.par2
  timeit "verify-single-turbo" "true" $TURBO v -q -q single.par2
fi
cd ..

rm -rf vmulti && mkdir vmulti && cd vmulti
rm -rf ../csingle
cp ../multi/*.bin .
$PP -s1M -r10% -o set -- $FILES >/dev/null 2>&1
timeit "verify-multi-parallel-parpar" "true" $PP2 v set.par2
timeit "verify-multi-t1-parpar" "true" $PP2 v -t1 set.par2
if [ -n "$TURBO" ]; then
  timeit "verify-multi-turbo" "true" $TURBO v -q -q set.par2
fi
cd ..

# ================= REPAIR =================
# corruption: 15MB overwritten mid-file (well inside the 10% repair capacity)
echo "--- repair" >&2
rm -rf rtest && mkdir rtest && cd rtest
cp ../multi/*.bin .
cp ../vmulti/*.par2 .
rm -rf ../vmulti
DAMAGE="cp ../multi/file5.bin file5.bin; dd if=/dev/urandom of=file5.bin bs=1M count=15 seek=40 conv=notrunc status=none"
timecpu "repair-corrupt-parpar" "$DAMAGE" $PP2 r set.par2
timeit "repair-corrupt-parpar" "$DAMAGE" $PP2 r set.par2
if [ -n "$TURBO" ]; then
  timecpu "repair-corrupt-turbo" "$DAMAGE" $TURBO r -q -q set.par2
  timeit "repair-corrupt-turbo" "$DAMAGE" $TURBO r -q -q set.par2
fi
cd ..
rm -rf rtest

# ================= SCAN (misaligned data) =================
# bytes DELETED mid-file misalign all subsequent data: forces sliding-window
# scan + repair - the classic damaged-usenet-download shape
echo "--- scan" >&2
rm -rf scan && mkdir scan && cd scan
for i in $(seq 1 20); do cp ../multi/file$i.bin .; done
$PP -s1M -r10% -o set -- $FILES >/dev/null 2>&1
# a 7.5 MiB region cut out mid-file: interior slices are lost, everything
# after shifts misaligned. the pristine source stays OUTSIDE the scan tree
# (a backup inside it would trivially satisfy the scanner and measure
# nothing), damage re-applied fresh per run, output validated at the end.
MISALIGN="cp ../multi/file5.bin file5.bin; python3 -c \"
data = open('file5.bin','rb').read()
cut0 = 40*1024*1024
cut1 = 47*1024*1024 + 512*1024
open('file5.bin','wb').write(data[:cut0] + data[cut1:])
\""
timeit "scan-misalign-parpar" "$MISALIGN" $PP2 r set.par2
if [ -n "$TURBO" ]; then
  timeit "scan-misalign-turbo" "$MISALIGN" $TURBO r -q -q set.par2
fi
$MISALIGN >/dev/null 2>&1
$PP2 r -q set.par2 >/dev/null 2>&1
for i in $(seq 1 20); do
  cmp -s "file$i.bin" "../multi/file$i.bin" || echo "WARNING: scan-repair output file$i.bin not byte-identical" >&2
done
cd ..
rm -rf scan
echo "DONE|$TAG"
