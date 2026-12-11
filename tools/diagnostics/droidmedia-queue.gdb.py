"""GDB Python trace for the Dialog-S libdroidmedia.so (see docs/AURORA_QT_HOST.md).

Source after stopping on SIGUSR1 between NativeOpen and the first Decode.
The daemon must be GDB's own child. No inferior functions are called.
Trace-only by default; PENGUDROID_BQ_REBIND_TEST=1 enables the scratch
experiment that resets a stale pool index before the plugin's lookup.
"""
import hashlib
import os
import struct
import sys
import time
import gdb

inf = gdb.selected_inferior()
repair = os.environ.get('PENGUDROID_BQ_REBIND_TEST') == '1'
if repair:
    # Never modify an attached process or the primary application daemon.
    cmd = open('/proc/%d/cmdline' % inf.pid, 'rb').read().split(b'\0')
    ppid = int(next(line.split()[1] for line in open('/proc/%d/status' % inf.pid)
                    if line.startswith('PPid:')))
    if ppid != os.getpid() or b'__daemon' not in cmd or b'--no-wayland' not in cmd:
        raise gdb.GdbError('rebind experiment requires a private daemon started by this GDB')
    if b'--socket' not in cmd or not cmd[cmd.index(b'--socket') + 1].startswith(b'/tmp/pd-bq.'):
        raise gdb.GdbError('rebind experiment requires a scratch /tmp/pd-bq.* socket')


def verified_base(suffix, digest):
    for line in open('/proc/%d/maps' % inf.pid):
        fields = line.rstrip().split(maxsplit=5)
        if len(fields) == 6 and fields[5].endswith(suffix) and int(fields[2], 16) == 0:
            with open(fields[5], 'rb') as binary:
                if hashlib.sha256(binary.read()).hexdigest() != digest:
                    raise gdb.GdbError('unsupported ABI for %s; not tracing' % suffix)
            return int(fields[0].split('-')[0], 16)
    raise gdb.GdbError('%s is not mapped' % suffix)


base = verified_base('/libdroidmedia.so', '2cdc95bf8ae4c35cec580625198c7d20185f18252bef0be94692cd13ceb2c37a')
plugin = verified_base('/libstreamcamera-droid.so', 'dba4c44d1f055c8b7e6ad110bb97677aeeb159da3a697698d24753970fd09d56')
trace_path = os.environ.get('PENGUDROID_BQ_TRACE_PATH')
events = open(trace_path, 'x', buffering=1) if trace_path else sys.stdout


def reg(name):
    return int(gdb.parse_and_eval('$' + name))


def load(addr, fmt):
    return struct.unpack('<' + fmt, inf.read_memory(addr, struct.calcsize('<' + fmt)))[0]


def thread():
    return gdb.selected_thread().ptid[1]


def emit(event, **fields):
    print('BQ ' + event + ' ' + ' '.join('%s=%s' % (key, value) for key, value in fields.items()),
          file=events)


# Key by consumer and slot, not just slot: a reopen creates a new consumer.
held = {}
releasing = {}
pool_epochs = {}
associations = {}


def acquire():
    status = reg('x0') & 0xffffffff
    if status:
        return
    q = reg('x19')
    sp = reg('sp')
    consumer = load(q + 24, 'Q')
    slot, frame = load(sp + 176, 'i'), load(sp + 168, 'Q')
    key = consumer, slot
    emit('ACQUIRE', q=hex(q), c=hex(consumer), slot=slot, frame=frame,
         pts_ns=load(sp + 72, 'q'), previous=held.get(key, '-'))
    held[key] = frame


def deliver():
    q, slot, buf = reg('x19'), reg('x24'), reg('x1')
    handle = load(buf + 96, 'Q')
    count = load(handle + 4, 'i') if handle else 0
    ids = []
    for i in range(count if 0 < count <= 16 else 0):
        fd = load(handle + 12 + i * 4, 'i')
        try:
            s = os.stat('/proc/%d/fd/%d' % (inf.pid, fd))
            ids.append('%d:%d' % (s.st_dev, s.st_ino))
        except OSError:
            ids.append('?')
    emit('CALLBACK', q=hex(q), slot=slot, object=hex(buf), frame=load(buf + 208, 'Q'),
         pts_ns=load(buf + 200, 'q'), fds=','.join(ids))


def release(source):
    consumer, slot, frame = reg('x0'), reg('x1') & 0xffffffff, reg('x2')
    key = consumer, slot
    releasing[thread()] = key, frame
    emit('RELEASE', path=source, c=hex(consumer), slot=slot, frame=frame,
         owning=held.get(key, '-'), t_ns=time.monotonic_ns())


def result():
    key, frame = releasing.pop(thread())
    status = reg('x0') & 0xffffffff
    status -= 0x100000000 if status & 0x80000000 else 0
    emit('RELEASE_RESULT', c=hex(key[0]), slot=key[1], frame=frame, status=status)
    if status == 0 and held.get(key) == frame:
        held.pop(key)


def pool_result(out_offset):
    incoming = reg('x20')
    obj = load(reg('sp') + out_offset, 'Q')
    output = load(obj + 32, 'Q') if obj else 0
    cached_pts = load(obj + 16, 'Q') if obj else '-'
    emit('POOL', incoming=hex(incoming), in_slot=load(incoming + 232, 'i'),
         in_frame=load(incoming + 208, 'Q'), in_pts_ns=load(incoming + 200, 'q'),
         user_data=load(incoming + 240, 'Q'), output=hex(output),
         out_frame=load(output + 208, 'Q') if output else '-',
         out_pts_us=cached_pts, same=incoming == output)


def association():
    obj = reg('x0')
    emit('ASSOC', object=hex(obj), slot=load(obj + 232, 'i'),
         frame=load(obj + 208, 'Q'), old=load(obj + 240, 'Q'), new=reg('x1'))


def pool_clear():
    pool = reg('x0')
    pool_epochs[pool] = pool_epochs.get(pool, 0) + 1
    emit('POOL_CLEAR', pool=hex(pool), size=(load(pool + 8, 'Q') - load(pool, 'Q')) // 16,
         epoch=pool_epochs[pool])


def pool_bind():
    # The plugin owns this DroidMediaBuffer and is about to store its index.
    pool, obj, index = reg('x19'), reg('x0'), reg('x1')
    associations[pool, obj] = (pool_epochs.get(pool, 0), index)


def pool_before_lookup():
    pool, obj = reg('x0'), reg('x1')
    old = associations.get((pool, obj))
    epoch = pool_epochs.get(pool, 0)
    if old is None or old[0] == epoch or old[1] == 0:
        return
    actual = load(obj + 240, 'Q')
    if actual != old[1]:
        return
    emit('STALE_ASSOC', pool=hex(pool), object=hex(obj), frame=load(obj + 208, 'Q'),
         index=actual, old_epoch=old[0], epoch=epoch)
    if repair:
        # The input is the live callback argument, not an object retained
        # from a previous pool epoch. A null index selects the plugin's
        # existing bind-and-retry branch. Only scratch process memory changes.
        inf.write_memory(obj + 240, struct.pack('<Q', 0))
        emit('REBIND', object=hex(obj), frame=load(obj + 208, 'Q'), old_index=actual)


class Trace(gdb.Breakpoint):
    def __init__(self, library_base, offset, fn):
        super().__init__('*%#x' % (library_base + offset), internal=True)
        self.fn = fn

    def stop(self):
        try:
            self.fn()
        except Exception as error:
            emit('TRACE_ERROR', err=repr(error))
        return False


# PCs immediately after acquire, at callback dispatch and either side of the
# actual releaseBuffer virtual call in each implementation. These offsets are
# only valid for the matching SHA-256 (not even for other Dialog-S builds).
Trace(base, 0x16880, acquire)
Trace(base, 0x16a40, deliver)
Trace(base, 0x15ee0, association)
for call, source in ((0x17474, 'buffer'), (0x173f8, 'slot'), (0x16aac, 'discard')):
    Trace(base, call, lambda source=source: release(source))
    Trace(base, call + 4, result)
# ProcessMediaBuffer's first lookup and fallback rebind+lookup follow two
# distinct C++ indirect-return call sites, with shared_ptr locals on stack.
Trace(plugin, 0x327a4, pool_clear)
Trace(plugin, 0x333d4, pool_bind)
Trace(plugin, 0x2ad58, pool_before_lookup)
Trace(plugin, 0x2ad5c, lambda: pool_result(72))
Trace(plugin, 0x2b00c, lambda: pool_result(88))
print('BQ TRACE_READY pid=%d base=%#x plugin=%#x rebind_test=%d' % (inf.pid, base, plugin, repair))
