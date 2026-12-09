#!/usr/bin/env perl
# A slow link for ssh, as a ProxyCommand: relays stdin/stdout to HOST:PORT and
# holds every chunk for DELAY ms in each direction, in order, so the round
# trip grows by 2 x DELAY. An optional RATE (kbit/s, each direction) makes the
# link a queue that sends that many bits per second; 0 is no cap. No loss, no
# jitter.
#
#   ProxyCommand perl delay-proxy.pl 127.0.0.1 2222 /path/delay_ms [/path/rate_kbps [/path/wire]]
#
# DELAY and RATE are numbers or files holding one, read once per connection,
# so a bench can change the link between app launches without rewriting its
# ssh_config. With a WIRE directory, the proxy keeps "<up> <down>" (bytes
# passed each way so far) in WIRE/<pid>, so a bench can count wire bytes.
use strict;
use warnings;
use IO::Socket::INET;
use IO::Select;
use Time::HiRes qw(time);

my ($host, $port, $delay, $rate, $wire) = @ARGV;
die "usage: delay-proxy.pl HOST PORT DELAY_MS|FILE [RATE_KBPS|FILE [WIRE_DIR]]\n" unless defined $delay;

sub number {
    my ($value) = @_;
    return 0 unless defined $value;
    if ($value !~ /^\d+(\.\d+)?$/) {
        open my $fh, '<', $value or die "delay-proxy: $value: $!\n";
        $value = <$fh> // 0;
        $value =~ s/\s+//g;
        $value = 0 if $value eq '';
    }
    return $value;
}
$delay = number($delay) / 1000;
# Bytes per second; 0 is no cap.
my $bytes_per_s = number($rate) * 1000 / 8;
# A capped link's buffer: what it sends in a quarter second, at least 16 KiB.
# A full buffer stops reading from its sender, so a flood backs up into the
# sender's socket instead of into an unbounded queue here. Only bytes not yet
# sent count: those already on the way are the delay's, not the buffer's.
my $queue_limit = $bytes_per_s ? ($bytes_per_s / 4 > 16384 ? $bytes_per_s / 4 : 16384) : 0;
# Whether a direction's buffer has room; if not, when it will.
sub room_at {
    my ($link, $now) = @_;
    return $now unless $bytes_per_s;
    my $free_at = $link->{busy} - $queue_limit / $bytes_per_s;
    return $free_at > $now ? $free_at : $now;
}
# Chunks go out in slices this large, so the first bytes of a large read
# arrive when they would on the link, not after the whole read.
my $slice = 4096;

my $sock = IO::Socket::INET->new(PeerAddr => $host, PeerPort => $port, Proto => 'tcp')
    or die "delay-proxy: connect $host:$port: $!\n";
$sock->setsockopt(6, 1, 1);    # TCP_NODELAY: the delay is ours, not Nagle's
binmode STDIN;
binmode STDOUT;

my $in = \*STDIN;
my $out = \*STDOUT;
# Per direction: a queue of [due, bytes], when the link is next free and the
# bytes passed.
my %up = (queue => [], busy => 0, passed => 0);
my %down = (queue => [], busy => 0, passed => 0);
my ($in_open, $sock_open, $up_shut) = (1, 1, 0);

my $wire_file = defined $wire && $wire ne '' ? "$wire/$$" : undef;
my ($wire_written, $wire_dirty) = (0, defined $wire_file);
sub write_wire {
    return unless $wire_file;
    if (open my $fh, '>', "$wire_file.tmp") {
        print $fh "$up{passed} $down{passed}\n";
        close $fh;
        rename "$wire_file.tmp", $wire_file;
    }
    ($wire_written, $wire_dirty) = (time, 0);
}
# ssh hangs up on its ProxyCommand when it exits: keep the final count.
$SIG{HUP} = $SIG{TERM} = $SIG{INT} = sub { write_wire(); exit 0 };
END { write_wire() if $wire_dirty }

sub enqueue {
    my ($link, $data, $now) = @_;
    for (my $off = 0; $off < length $data; $off += $slice) {
        my $piece = substr($data, $off, $slice);
        my $sent = $now;
        if ($bytes_per_s) {
            $sent = $link->{busy} > $now ? $link->{busy} : $now;
            $sent += length($piece) / $bytes_per_s;
            $link->{busy} = $sent;
        }
        push @{$link->{queue}}, [$sent + $delay, $piece];
    }
}

sub drain {
    my ($link, $fh, $now) = @_;
    my $queue = $link->{queue};
    while (@$queue && $queue->[0][0] <= $now) {
        my $data = shift(@$queue)->[1];
        my $off = 0;
        while ($off < length $data) {
            my $n = syswrite($fh, $data, length($data) - $off, $off);
            exit 0 unless defined $n;
            $off += $n;
        }
        $link->{passed} += length $data;
        $wire_dirty = 1 if $wire_file;
    }
}

while (1) {
    my $now = time;
    drain(\%up, $sock, $now);
    drain(\%down, $out, $now);
    write_wire() if $wire_dirty && $now - $wire_written >= 0.05;
    if (!$in_open && !@{$up{queue}} && !$up_shut) { shutdown($sock, 1); $up_shut = 1 }
    exit 0 if !$sock_open && !@{$down{queue}};
    my $sel = IO::Select->new;
    my ($up_room, $down_room) = (room_at(\%up, $now), room_at(\%down, $now));
    $sel->add($in) if $in_open && $up_room <= $now;
    $sel->add($sock) if $sock_open && $down_room <= $now;
    my @due = map { $_->{queue}[0][0] } grep { @{$_->{queue}} } (\%up, \%down);
    push @due, $up_room if $in_open && $up_room > $now;
    push @due, $down_room if $sock_open && $down_room > $now;
    push @due, $wire_written + 0.05 if $wire_dirty;
    my $timeout;
    if (@due) {
        my $first = (sort { $a <=> $b } @due)[0];
        $timeout = $first - time;
        $timeout = 0 if $timeout < 0;
    }
    last if !$sel->count && !@due;
    my @ready = $sel->count ? $sel->can_read($timeout) : do { select(undef, undef, undef, $timeout); () };
    $now = time;
    for my $fh (@ready) {
        my $buf;
        my $n = sysread($fh, $buf, 65536);
        if ($fh == $in) {
            if (!$n) { $in_open = 0; next }
            enqueue(\%up, $buf, $now);
        } else {
            if (!$n) { $sock_open = 0; next }
            enqueue(\%down, $buf, $now);
        }
    }
}
