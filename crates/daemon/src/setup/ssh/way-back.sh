#!/bin/sh
# The way back for a change to SSH that `jack-pilot setup` made and that nobody has confirmed yet.
#
# launchd runs this as root, at once and then every few seconds, also after a restart. When the time is up, it
# brings back what was there before the change, and then removes itself. It needs nothing of Jack Pilot.
#
# Whatever it can't tell means that the time is up: too early does no harm, too late can.
#
# Its arguments are fixed in the plist: the folder of its files, the file of sshd, the plist, and launchctl.

umask 022
[ $# -eq 4 ] || exit 64
own=$1 conf=$2 plist=$3 launchctl=$4
script=$own/ssh-way-back.sh
old=$own/ssh-way-back.old
since=$own/ssh-way-back.since
ran=$own/ssh-way-back.ran
new=$own/ssh-way-back.new
next=$own/ssh-way-back.next

# The file says in which run of the system the time began, and at which second of it. That clock goes on while
# the Mac sleeps, and nobody can set it. After a restart it begins anew, so then the time is up at once.
is_up() {
  { read -r boot start more <"$since"; } 2>/dev/null || return 0
  now_boot=$(/usr/sbin/sysctl -n kern.bootsessionuuid 2>/dev/null) || return 0
  now=$(/usr/sbin/sysctl -n kern.monotonicclock 2>/dev/null) || return 0
  [ -n "$boot" ] && [ -z "$more" ] && [ "$boot" = "$now_boot" ] || return 0
  for number in "$start" "$now"; do
    case $number in
      '' | *[!0-9]* | 0?* | ???????????*) return 0 ;;
    esac
  done
  [ "$now" -ge "$start" ] || return 0
  # A little less than 5 minutes, because launchd does not run this every second.
  [ $((now - start)) -ge 285 ]
}

if ! is_up; then
  # The setup changes nothing before it has seen this file with this content.
  [ -w "${conf%/*}" ] && /bin/cp "$since" "$ran"
  exit 0
fi

# Until the script is gone, all of this can run again from the start: launchd does that if it fails.

# If the change is still to come, this is the file that it moves to sshd. Without it, a command that still waits
# for a password can only fail. So the change came before this line and is taken back below, or it never comes.
/bin/rm -f "$next" || exit 1

if [ -e "$old" ]; then
  # In one step, so that sshd never finds half a file. And not beside it, because sshd reads each file there.
  /bin/cp -p "$old" "$new" && /bin/mv -f "$new" "$conf" || exit 1
else
  /bin/rm -f "$conf" || exit 1
fi
/bin/sync

# First what could start this again. Without the old file, another run would take the restored one away.
/bin/rm -f "$plist" "$script" || exit 1
/bin/rm -f "$old" "$since" "$ran" "$new"
/bin/rmdir "$own" 2>/dev/null
# This ends the script too, so it comes last.
exec "$launchctl" bootout system/dev.jackpilot.ssh-way-back
