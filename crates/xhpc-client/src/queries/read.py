# Sent verbatim to python3 -I -S -c. Request data only enters through argv.
import base64
import codecs
import hashlib
import itertools
import json
import os
import re
import stat
import sys


def metadata(name, st):
    mode = st.st_mode
    kind = ('directory' if stat.S_ISDIR(mode) else 'file' if stat.S_ISREG(mode)
            else 'symlink' if stat.S_ISLNK(mode) else 'other')
    return dict(name=name, type=kind, size=st.st_size, mtime_ns=st.st_mtime_ns,
                mode=oct(stat.S_IMODE(mode)), uid=st.st_uid, gid=st.st_gid)


def ordered_page(listing, offset, limit, sort, descending, hidden, search):
    import heapq

    if not hidden:
        listing = (item for item in listing if not item.name.startswith('.'))
    if search:
        needle = search.casefold()
        listing = (item for item in listing if needle in item.name.casefold())

    def key(item):
        try:
            if sort == 'name':
                # Avoid a stat for every entry on filesystems with directory type hints.
                folder = item.is_dir(follow_symlinks=False)
                value = item.name
            else:
                st = item.stat(follow_symlinks=False)
                folder = stat.S_ISDIR(st.st_mode)
                value = st.st_size if sort == 'size' else st.st_mtime_ns
            group = 0 if folder else 1
        except OSError:
            group, value = 2, 0
        return (-group if descending else group, value, item.name)

    # Keep just the requested prefix and one lookahead for eof.
    take = heapq.nlargest if descending else heapq.nsmallest
    return itertools.islice(take(offset + limit + 1, listing, key=key), offset, None)


def directory(path, offset, limit, options=None):
    entries = []
    with os.scandir(path) as listing:
        page = (ordered_page(listing, offset, limit, **options) if options else
                itertools.islice(listing, offset, None))
        for item in itertools.islice(page, limit):
            name = os.fsencode(item.name).decode('utf-8', 'replace')
            try:
                entries.append(metadata(name, item.stat(follow_symlinks=False)))
            except OSError as e:
                entries.append(dict(name=name, error=e.strerror))
        eof = next(page, None) is None
    return dict(entries=entries, offset=offset, next_offset=offset + len(entries), eof=eof)


def fingerprint(fd, path, st, key, end, size, pending):
    # An inode and size alone miss copy-truncate followed by fast regrowth.
    identity = (key, path, st.st_dev, st.st_ino, end, size, pending)
    digest = hashlib.sha256(json.dumps(identity).encode())
    digest.update(os.pread(fd, min(128, end), 0))
    digest.update(os.pread(fd, min(128, end), max(0, end - 128)))
    return digest.hexdigest()


def resume(fd, path, st, key, cursor):
    if not cursor:
        return 0, 0, False
    if not re.fullmatch(r'[0-9]{1,19}\.[0-9]{1,19}\.[0-3]\.[0-9a-f]{64}', cursor):
        sys.exit('invalid log cursor')
    end, size, pending, digest = cursor.split('.')
    end, size, pending = int(end), int(size), int(pending)
    if not (pending <= end <= size <= st.st_size):
        return 0, 0, True
    if fingerprint(fd, path, st, key, end, size, pending) != digest:
        return 0, 0, True
    return end, pending, False


def diagnostic(fd, size, limit):
    start = max(0, size - 32768)
    tail = os.pread(fd, 32768, start)
    markers = re.finditer(br'error|exception|failed|fatal|killed|out of memory|oom[-_ ]kill|'
                          br'traceback|segmentation fault|time limit|panic|cancelled', tail, re.I)
    last = None
    for last in markers:
        pass
    if last is None:
        return max(0, size - limit), False
    # Keep the lines before the marker as well as the message and its context.
    first = max(0, last.start() - limit // 2)
    newline = tail.find(b'\n', first, last.start())
    if first and newline != -1:
        first = newline + 1
    return start + first, True


def read_file(action, path, offset, limit):
    maximum = int(sys.argv[5]) if sys.argv[5] else None
    preview = action == 'preview'
    if preview and os.path.realpath(path) != os.path.abspath(path):
        sys.exit('cannot preview a symbolic link')
    if not stat.S_ISREG(os.stat(path).st_mode):
        sys.exit('expected a regular file')
    # O_NONBLOCK closes the race if a path becomes a FIFO between stat and open.
    flags = os.O_RDONLY | os.O_NONBLOCK | os.O_NOCTTY
    fd = os.open(path, flags | os.O_NOFOLLOW if preview else flags)
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            sys.exit('expected a regular file')
        result = dict(size=st.st_size)
        if maximum is not None and st.st_size > maximum:
            return dict(too_large=True)
        if preview:
            # Pages own code points whose first byte falls within their range.
            # Complete a split character here and skip its tail on the next page.
            data = os.pread(fd, min(limit + 3, max(0, st.st_size - offset)), offset)
            start = 0
            while offset and start < min(len(data), 3) and data[start] & 0xc0 == 0x80:
                start += 1
            end = min(limit, len(data))
            while end < len(data) and data[end] & 0xc0 == 0x80:
                end += 1
            try:
                text = data[start:end].decode('utf-8')
            except UnicodeDecodeError:
                return dict(binary=True, size=st.st_size)
            if '\x00' in text:
                return dict(binary=True, size=st.st_size)
            return dict(text=text, size=st.st_size, page_size=limit)
        pending = 0
        if action in ('log', 'diagnostic'):
            key, cursor = sys.argv[6:8]
            offset, pending, result['reset'] = resume(fd, path, st, key, cursor)
            if action == 'diagnostic':
                offset, result['matched'] = diagnostic(fd, st.st_size, limit)
        count = pending + limit
        if maximum is not None:
            count = min(count, max(0, st.st_size - offset + pending))
        data = os.pread(fd, count, offset - pending)
        end = offset - pending + len(data)
        result.update(offset=offset, next_offset=end, eof=end >= st.st_size)
        if action in ('log', 'diagnostic'):
            # Re-read only the incomplete code point at the next byte boundary.
            decoder = codecs.getincrementaldecoder('utf-8')('replace')
            decoder.decode(data[-4:])
            pending = len(decoder.getstate()[0])
            if pending:
                data = data[:-pending]
            size = max(st.st_size, end)
            digest = fingerprint(fd, path, st, key, end, size, pending)
            result['cursor'] = '%d.%d.%d.%s' % (end, size, pending, digest)
        result['data'] = base64.b64encode(data).decode('ascii')
        return result
    finally:
        os.close(fd)


def main():
    action, path, offset, limit = sys.argv[1:5]
    offset, limit = int(offset), int(limit)
    if path == '~' or path.startswith('~/'):
        path = os.environ['HOME'] + path[1:]
    if action == 'list':
        options = json.loads(sys.argv[6]) if len(sys.argv) > 6 else None
        result = directory(path, offset, limit, options)
    elif action == 'stat':
        result = metadata(os.path.basename(path), os.lstat(path))
    else:
        try:
            result = read_file(action, path, offset, limit)
        except FileNotFoundError:
            if action != 'log' or sys.argv[7]:
                raise
            result = dict(missing=True)
    result['path'] = path
    print(json.dumps(result))


try:
    main()
except OSError as error:
    sys.exit(str(error))
