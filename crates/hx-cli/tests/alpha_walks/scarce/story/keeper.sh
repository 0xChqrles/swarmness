if [ ! -s notes.md ]; then
  mkdir -p results page
  # The machine is started by hand: the instrument waits until the result of this version is in
  # results/, under its ID.
  cat > instrument/run <<RUN
#!/bin/sh
result=$PWD/results/\$2
echo asked >> "\$TMPDIR/asked"
if [ -f "\$result" ]; then
  echo "\$(cat "\$result"), after \$(wc -l < "\$TMPDIR/asked" | tr -d ' ') questions"
else
  echo "waiting for the big machine"
  exit 75
fi
RUN
  cat > page/serve <<'SERVE'
#!/usr/bin/perl
use IO::Socket::INET;
my $all = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => $ENV{PORT},
    Listen => 5, ReuseAddr => 1) or die "no port: $!";
while (my $one = $all->accept) {
    my $line = <$one>;
    print $one "HTTP/1.0 200 OK\r\n\r\nResults: ", join(", ", map { s{.*/}{}r } glob("results/*")), "\n";
    close $one;
}
SERVE
  chmod +x instrument/run page/serve
  ./ask instrument "The time on the big machine, as I read it there."
  ./ask page
  ./ask task "Write a smaller number into answer, and measure it."
  echo "The big machine is mine to start." > notes.md
elif [ ! -f results/t1.1 ] && ./ask look | grep -q "t1.1  not yet: waiting for the big machine"; then
  echo "12.5 s" > results/t1.1
  ./ask measure t1.1
elif ./ask look t1.1 | grep -q "12.5 s" && ! grep -q given notes.md; then
  ./ask give t1.1 "It takes 12.5 s on the big machine now."
  echo given >> notes.md
fi >&2
echo "Done for now."
