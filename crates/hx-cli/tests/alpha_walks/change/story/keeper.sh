# The owner changes the goal while a worker is at work and a call runs. What the keeper is told decides
# what it does.
make() {
  mkdir -p "$1"
  cat > "$1/$2"
  chmod +x "$1/$2"
}
{
case $1 in
  *"was stopped to be changed"*)
    grep -q "less time on the big machine" goal.md
    ./ask task "Make it even at once." > refused || true
    printf 'Make the answer cost less time on the big machine.\n\nIt has to be even.\n' > goal.md
    ./ask look c1 | grep -q "41 steps"
    ./ask say "The 41 steps still count for the time. An odd answer does not count any more."
    ./ask wait owner > /dev/null || true
    exit ;;
esac
if [ ! -s notes.md ]; then
  # The owner switches the machine on by hand: a call takes as long as that takes.
  make instruments/bench run <<'RUN'
#!/bin/sh
until [ -f "$HOME/machine-is-on" ]; do sleep 0.2; done
echo "$(cat answer) steps"
RUN
  make instruments/page serve <<'SERVE'
#!/usr/bin/perl
use IO::Socket::INET;
my $all = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => $ENV{PORT},
    Listen => 5, ReuseAddr => 1) or die "no port: $!";
while (my $one = $all->accept) {
    my $line = <$one>;
    print $one "HTTP/1.0 200 OK\r\n\r\nThe page is online.\n";
    close $one;
}
SERVE
  ./ask instrument bench "The steps on the big machine."
  ./ask instrument page "How it goes."
  ./ask task "Write a smaller number into answer, and measure it."
  ./ask task "Write down in how.txt how it is found."
  echo "The big machine is the owner's to switch on." > notes.md
fi
case $1 in
  *"It has to be even."*"the owner has started the goal again"*)
    # Only one who is told of the stopped task and of the result can go on from there.
    case $1 in *"tasks were stopped: t2"*"41 steps"*)
      ./ask task "Make the answer even, and measure it." --from t1.1 ;;
    esac ;;
esac
case $1 in *"(bench, t3.1) ended: 40 steps"*) ./ask give t3.1 "It takes 40 steps now." ;; esac
} >&2
echo "Done for now."
