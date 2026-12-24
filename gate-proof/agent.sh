#!/bin/sh
# Fake agent: leads write every plan/review file at once (the old done
# checks would pass immediately), then keep reviewing for 4s before
# reporting h1 done. Builders must not start in that window.
echo start-$H1_UNIT >> order.log
case $H1_UNIT in
jason-1)
  mkdir -p plan/round-1
  for n in barracks factory starport; do
    echo job > plan/round-1/$n.md
    echo test -f built-$n > plan/round-1/$n.check
  done
  echo test -f merged > plan/round-1/fusion.check
  echo plan-files-written >> order.log
  sleep 4
  echo jason-review-finished >> order.log
  h1 done
  sleep 30
  ;;
lucia-1)
  while [ ! -f plan/round-1/fusion.check ]; do sleep 0.2; done
  echo draft > plan/round-1/review.md
  echo review-file-written >> order.log
  sleep 4
  echo lucia-review-finished >> order.log
  h1 done
  sleep 30
  ;;
barracks-1|factory-1|starport-1)
  n=${H1_UNIT%-1}
  echo built > built-$n
  h1 done
  sleep 30
  ;;
fusion_core-1)
  echo merged > merged
  h1 done
  sleep 30
  ;;
esac
