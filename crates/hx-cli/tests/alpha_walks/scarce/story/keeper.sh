# Each start is for something that an instrument did: $1 says what.
make() {
  mkdir -p "$1"
  cat > "$1/$2"
  chmod +x "$1/$2"
}
{
if [ ! -s notes.md ]; then
  # The owner switches the machine on by hand: a call takes as long as that takes.
  make instruments/bench run <<'RUN'
#!/bin/sh
until [ -f "$HOME/machine-is-on" ]; do sleep 0.2; done
sleep 1
echo "$(cat answer) steps in 12.5 s"
RUN
  make instruments/queue run <<'RUN'
#!/bin/sh
mkdir -p "$HX_DATA/jobs"
touch "$HX_DATA/jobs/$1"
echo "$1 is in the queue"
RUN
  # One at a time gets its turn.
  make instruments/queue serve <<'SERVE'
#!/bin/sh
while sleep 0.2; do
  for job in jobs/*; do
    [ -f "$job" ] && rm "$job" && ask wake "it is the turn of ${job#jobs/}"
  done
done
SERVE
  make instruments/page serve <<'SERVE'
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
  make instruments/page stop <<'STOP'
#!/bin/sh
sleep 1
echo "the page is closed" >> closed
STOP
  mkdir -p instruments/page/data/results
  ./ask instrument bench "The time on the big machine."
  ./ask instrument queue "Who may use the big machine next."
  ./ask instrument page "The versions with a result."
  ./ask task "Write a smaller number into answer, and measure it."
  echo "The big machine is the owner's to switch on." > notes.md
fi
case $1 in *"(bench, t1.1) was cut off: "*) ./ask run --version t1.1 bench ;; esac
case $1 in *"(bench, t1.1) ended: 42 steps"*) ./ask run queue t1.1 ;; esac
case $1 in *"queue says: it is the turn of t1.1"*)
  touch instruments/page/data/results/t1.1
  ./ask instrument queue --drop "Nothing waits any more."
  ./ask give t1.1 "It takes 12.5 s on the big machine now." ;;
esac
} >&2
echo "Done for now."
