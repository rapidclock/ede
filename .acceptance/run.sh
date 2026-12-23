# run.sh KIND STYLE NAME... : the shared scenarios in one real terminal
export ACC_NATIVE=$1 ACC_STYLE=$2; shift 2
pkill -x Terminal; pkill -x iTerm2; sleep 1; bash /tmp/acc/style.sh $ACC_STYLE
echo "$(date -u +%FT%TZ) $(shasum -a 256 "$EDE_NEW" | cut -c1-16) $(sw_vers -productVersion)" >> $ACC_OUT/build.txt
for n in "$@"; do
  # What one scenario left open must not stop the next one.
  [ $ACC_NATIVE = iTerm2 ] && { pkill -x iTerm2; sleep 1.5; }
  L=$ACC_OUT/$ACC_NATIVE-$n-$ACC_STYLE.log; t=$(date +%s)
  ACC_ROOT=/tmp/ede-acc-$ACC_NATIVE-$n perl -e 'alarm 700; exec @ARGV' /tmp/venv/bin/python -u /tmp/acc/$n.py > $L 2>&1; c=$?; echo "exit $c" >> $L
  echo "##### $ACC_NATIVE $ACC_STYLE $n $(($(date +%s) - t)) s"; grep -E '^(PASS|FAIL|exit|\()|Error' $L | cut -c1-200
  [ $c = 0 ] || screencapture -x $ACC_OUT/$ACC_NATIVE-$n-$ACC_STYLE-end.png
  # Without a working driver, which makes this picture, the rest would only take time.
  if [ $n = look ] && [ ! -e $ACC_OUT/$ACC_NATIVE-$ACC_STYLE-strip.png ]; then break; fi
done
