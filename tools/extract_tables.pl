#!/usr/bin/env perl
# Extracts the register tables from FHEM's 00_THZ.pm and dumps them as JSON.
#
#   perl tools/extract_tables.pl path/to/00_THZ.pm > data/thz-registers.json
#
# (Yes, the one Perl script in this repository exists to get rid of Perl.)
#
# The tables are the work of immi and the FHEM community (GPL-2.0-or-later),
# based on Robert Penz' protocol analysis: http://robert.penz.name/heat-pump-lwz/
use strict;
use warnings;
use JSON::PP;

my $file = shift or die "usage: $0 00_THZ.pm\n";
open(my $fh, '<', $file) or die "cannot open $file: $!";
my $src = do { local $/; <$fh> };
close($fh);

# Everything between the parsing table and THZ_Initialize is plain data.
my ($start) = $src =~ /^(my %parsinghash = \(.*?)^sub THZ_Initialize/ms
  or die "table section not found";
my ($version) = $src =~ /my \$thzversion = "([^"]+)"/;

our (%parsinghash, %setsX39technician, %sets439539common, %sets439only, %sets539only,
     %sets206, %setsonly214, %getsonly439, %getsonly539, %getsonly2xx, %getsonly206,
     %getsonly214, %getsonly214j, %sets, %gets, %OpMode, %Rev_OpMode, %OpModeHC,
     %opMode2, %SomWinMode, %weekday, %faultmap);
$start =~ s/^my (%\w+)/$1/mg;
$start =~ s/^\s*my (%getsonly214j)/$1/mg;
eval $start;
die $@ if $@;

my %single = map { $_ => 1 } qw(0clean 1clean 2opmode 4temp 5temp 6gradient 9holy);
my %names = (
  FCtime   => [qw(weekday hour min sec year month day)],
  '7prog'  => [qw(start end)],
  '8party' => [qw(start end)],
);

my %layouts;
for my $type (sort keys %parsinghash) {
  my @fields;
  my $i = 0;
  for my $f (@{ $parsinghash{$type} }) {
    my ($title, $pos, $len, $kind, $div) = @$f;
    (my $name = $title) =~ s/[\s:]//g;
    $name = 'value' if $single{$type};
    $name = $names{$type}[$i] if $names{$type};
    $kind = 'na' if $kind =~ /^n\.a/;
    push @fields, { name => $name, pos => $pos + 0, len => $len + 0, kind => $kind, div => $div + 0 };
    $i++;
  }
  $layouts{$type} = \@fields;
}

sub regs {
  my ($h) = @_;
  my @out;
  for my $name (sort keys %$h) {
    my %r = (name => $name);
    for my $k (qw(cmd2 cmd3 parent type)) {
      $r{$k} = $h->{$name}{$k} if defined $h->{$name}{$k};
    }
    for my $k (qw(argMin argMax)) {
      $r{$k} = "" . $h->{$name}{$k} if defined $h->{$name}{$k};
    }
    if (defined $h->{$name}{unit}) {
      (my $u = $h->{$name}{unit}) =~ s/^\s+|\s+$//g;
      $r{unit} = $u if length $u;
    }
    push @out, \%r;
  }
  return \@out;
}

my %out = (
  source  => "FHEM 00_THZ.pm v$version",
  layouts => \%layouts,
  groups  => {
    sets439539common  => regs(\%sets439539common),
    sets439only       => regs(\%sets439only),
    sets539only       => regs(\%sets539only),
    setsX39technician => regs(\%setsX39technician),
    sets206           => regs(\%sets206),
    setsonly214       => regs(\%setsonly214),
    getsonly439       => regs(\%getsonly439),
    getsonly539       => regs(\%getsonly539),
    getsonly2xx       => regs(\%getsonly2xx),
    getsonly206       => regs(\%getsonly206),
    getsonly214       => regs(\%getsonly214),
    getsonly214j      => regs(\%getsonly214j),
  },
  maps => {
    opmode     => \%OpMode,
    opmodehc   => \%OpModeHC,
    opmode2    => \%opMode2,
    somwinmode => \%SomWinMode,
    weekday    => \%weekday,
    faultmap   => \%faultmap,
  },
);
binmode(STDOUT, ':raw');
print JSON::PP->new->canonical->pretty->encode(\%out);
