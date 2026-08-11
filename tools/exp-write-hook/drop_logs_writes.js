/**
 * ACDF exp: silent-drop writes to Codex logs_* (fake success).
 * Reports per-process counters to acdf-guardian.exe over Frida stdout.
 * Destructive direct experiment only. A 4/4 attachment test overwrote SQLite
 * page 1 because fake WriteFile success did not preserve file-pointer semantics.
 * This file is never loaded by the daemon/GUI Guardian. Counters are intercepted
 * host write calls/bytes, not physical NAND writes or erases.
 */

'use strict';

const tracked = new Set();
const stats = {
  createHit: 0,
  dropWrite: 0,
  dropBytes: 0,
  realWrite: 0,
  flushDrop: 0,
  startedAt: Date.now(),
};

function log(msg) {
  console.log('[acdf-drop] ' + msg);
}

function emit(kind, error) {
  const event = {
    type: kind,
    pid: Process.id,
    createHit: stats.createHit,
    dropWrite: stats.dropWrite,
    dropBytes: stats.dropBytes,
    realWrite: stats.realWrite,
    flushDrop: stats.flushDrop,
    tracked: tracked.size,
    seconds: +((Date.now() - stats.startedAt) / 1000).toFixed(1),
  };
  if (error) event.error = String(error);
  console.log('ACDF_EVENT ' + JSON.stringify(event));
}

function pathLooksLikeCodexLog(p) {
  if (!p) return false;
  const s = p.replace(/\//g, '\\').toLowerCase();
  if (s.indexOf('.codex') < 0) return false;
  if (s.indexOf('state_') >= 0) return false;
  if (s.indexOf('goals_') >= 0) return false;
  if (s.indexOf('memories_') >= 0) return false;
  return (
    s.indexOf('logs_') >= 0 &&
    (s.indexOf('.sqlite') >= 0 || s.indexOf('-wal') >= 0 || s.indexOf('-shm') >= 0)
  );
}

function readWString(ptr) {
  try {
    if (ptr.isNull()) return null;
    return ptr.readUtf16String();
  } catch (e) {
    return null;
  }
}

function trackHandle(h, path) {
  if (h.isNull() || h.toInt32() === -1) return;
  const key = h.toString();
  if (tracked.has(key)) return;
  tracked.add(key);
  stats.createHit++;
  log('TRACK ' + path + ' handle=' + key);
}

function untrackHandle(h) {
  if (h.isNull()) return;
  tracked.delete(h.toString());
}

function isTracked(h) {
  if (h.isNull()) return false;
  return tracked.has(h.toString());
}

// Attach may happen after SQLite opened its files. Seed those already-open
// handles so automatic guarding does not depend on a later reopen.
function seedExistingHandles() {
  const NtQuerySystemInformation = new NativeFunction(
    Module.findExportByName('ntdll.dll', 'NtQuerySystemInformation'),
    'int32',
    ['uint32', 'pointer', 'uint32', 'pointer']
  );
  const GetFinalPathNameByHandleW = new NativeFunction(
    Module.findExportByName('kernel32.dll', 'GetFinalPathNameByHandleW'),
    'uint32',
    ['pointer', 'pointer', 'uint32', 'uint32']
  );
  const SYSTEM_EXTENDED_HANDLE_INFORMATION = 64;
  let size = 1024 * 1024;
  let table = null;
  for (let attempt = 0; attempt < 8; attempt++) {
    const buf = Memory.alloc(size);
    const needed = Memory.alloc(4);
    const status = NtQuerySystemInformation(
      SYSTEM_EXTENDED_HANDLE_INFORMATION,
      buf,
      size,
      needed
    );
    if (status === 0) {
      table = buf;
      break;
    }
    const requested = needed.readU32();
    size = Math.max(size * 2, requested + 65536);
  }
  if (table === null) throw new Error('NtQuerySystemInformation(handles) failed');

  const ps = Process.pointerSize;
  const headerSize = ps * 2;
  const entrySize = ps === 8 ? 40 : 28;
  const reported = ps === 8 ? table.readU64().toNumber() : table.readU32();
  const count = Math.min(reported, Math.floor((size - headerSize) / entrySize));
  const pathBuf = Memory.alloc(8192);
  let seeded = 0;
  for (let i = 0; i < count; i++) {
    const entry = table.add(headerSize + i * entrySize);
    const pid = entry.add(ps).readPointer().toUInt32();
    if (pid !== Process.id) continue;
    const handle = entry.add(ps * 2).readPointer();
    try {
      const n = GetFinalPathNameByHandleW(handle, pathBuf, 4096, 0);
      if (n > 0 && n < 4096) {
        const path = pathBuf.readUtf16String(n);
        if (pathLooksLikeCodexLog(path)) {
          trackHandle(handle, path);
          seeded++;
        }
      }
    } catch (e) {
      /* not a file handle */
    }
  }
  log('seeded existing log handles=' + seeded);
}

// --- CreateFileW ---
(function hookCreateFileW() {
  const CreateFileW = Module.findExportByName('kernel32.dll', 'CreateFileW');
  if (!CreateFileW) {
    log('CreateFileW missing');
    return;
  }
  Interceptor.attach(CreateFileW, {
    onEnter(args) {
      this.path = readWString(args[0]);
      this.want = pathLooksLikeCodexLog(this.path);
    },
    onLeave(retval) {
      if (this.want) trackHandle(retval, this.path);
    },
  });
  log('hook CreateFileW');
})();

(function hookCreateFile2() {
  const CreateFile2 = Module.findExportByName('kernel32.dll', 'CreateFile2');
  if (!CreateFile2) return;
  Interceptor.attach(CreateFile2, {
    onEnter(args) {
      this.path = readWString(args[0]);
      this.want = pathLooksLikeCodexLog(this.path);
    },
    onLeave(retval) {
      if (this.want) trackHandle(retval, this.path);
    },
  });
  log('hook CreateFile2');
})();

(function hookNtCreateFile() {
  const NtCreateFile = Module.findExportByName('ntdll.dll', 'NtCreateFile');
  if (!NtCreateFile) return;
  Interceptor.attach(NtCreateFile, {
    onEnter(args) {
      this.outHandle = args[0];
      this.want = false;
      this.path = null;
      try {
        const oa = args[2];
        if (oa.isNull()) return;
        const objectName = oa.add(Process.pointerSize === 8 ? 16 : 8).readPointer();
        if (objectName.isNull()) return;
        const len = objectName.readU16();
        const buf = objectName.add(Process.pointerSize === 8 ? 8 : 4).readPointer();
        if (buf.isNull() || len === 0) return;
        this.path = buf.readUtf16String(len / 2);
        this.want = pathLooksLikeCodexLog(this.path);
      } catch (e) {
        /* ignore */
      }
    },
    onLeave(retval) {
      if (!this.want || this.outHandle.isNull()) return;
      try {
        if (retval.toInt32() === 0) {
          trackHandle(this.outHandle.readPointer(), this.path);
        }
      } catch (e) {
        /* ignore */
      }
    },
  });
  log('hook NtCreateFile');
})();

(function hookWriteFile() {
  const WriteFile = Module.findExportByName('kernel32.dll', 'WriteFile');
  if (!WriteFile) return;
  const orig = new NativeFunction(WriteFile, 'int', [
    'pointer',
    'pointer',
    'uint32',
    'pointer',
    'pointer',
  ]);
  Interceptor.replace(
    WriteFile,
    new NativeCallback(
      function (hFile, lpBuffer, nBytes, lpWritten, lpOverlapped) {
        if (isTracked(hFile)) {
          stats.dropWrite++;
          stats.dropBytes += nBytes;
          if (!lpWritten.isNull()) {
            try {
              lpWritten.writeU32(nBytes);
            } catch (e) {}
          }
          if (stats.dropWrite <= 5 || stats.dropWrite % 200 === 0) {
            log(
              'DROP WriteFile #' +
                stats.dropWrite +
                ' bytes=' +
                nBytes +
                ' totalDropped=' +
                stats.dropBytes
            );
          }
          return 1;
        }
        stats.realWrite++;
        return orig(hFile, lpBuffer, nBytes, lpWritten, lpOverlapped);
      },
      'int',
      ['pointer', 'pointer', 'uint32', 'pointer', 'pointer']
    )
  );
  log('hook WriteFile');
})();

(function hookWriteFileEx() {
  const WriteFileEx = Module.findExportByName('kernel32.dll', 'WriteFileEx');
  if (!WriteFileEx) return;
  const orig = new NativeFunction(WriteFileEx, 'int', [
    'pointer',
    'pointer',
    'uint32',
    'pointer',
    'pointer',
  ]);
  Interceptor.replace(
    WriteFileEx,
    new NativeCallback(
      function (hFile, lpBuffer, nBytes, lpOverlapped, lpCompletion) {
        if (isTracked(hFile)) {
          stats.dropWrite++;
          stats.dropBytes += nBytes;
          if (stats.dropWrite <= 3) log('DROP WriteFileEx bytes=' + nBytes);
          return 1;
        }
        return orig(hFile, lpBuffer, nBytes, lpOverlapped, lpCompletion);
      },
      'int',
      ['pointer', 'pointer', 'uint32', 'pointer', 'pointer']
    )
  );
  log('hook WriteFileEx');
})();

(function hookNtWriteFile() {
  const NtWriteFile = Module.findExportByName('ntdll.dll', 'NtWriteFile');
  if (!NtWriteFile) return;
  const orig = new NativeFunction(NtWriteFile, 'int32', [
    'pointer',
    'pointer',
    'pointer',
    'pointer',
    'pointer',
    'pointer',
    'uint32',
    'pointer',
    'pointer',
  ]);
  Interceptor.replace(
    NtWriteFile,
    new NativeCallback(
      function (
        FileHandle,
        Event,
        ApcRoutine,
        ApcContext,
        IoStatusBlock,
        Buffer,
        Length,
        ByteOffset,
        Key
      ) {
        if (isTracked(FileHandle)) {
          stats.dropWrite++;
          stats.dropBytes += Length;
          if (!IoStatusBlock.isNull()) {
            try {
              // IO_STATUS_BLOCK is two pointer-sized fields. Writing Information
              // as a pointer avoids Frida number->UInt64 conversion yielding zero.
              IoStatusBlock.writePointer(ptr(0));
              IoStatusBlock.add(Process.pointerSize).writePointer(ptr(Length));
            } catch (e) {
              log('IO_STATUS_BLOCK write failed: ' + e);
            }
          }
          if (stats.dropWrite <= 5 || stats.dropWrite % 200 === 0) {
            log('DROP NtWriteFile bytes=' + Length + ' total=' + stats.dropBytes);
          }
          return 0;
        }
        return orig(
          FileHandle,
          Event,
          ApcRoutine,
          ApcContext,
          IoStatusBlock,
          Buffer,
          Length,
          ByteOffset,
          Key
        );
      },
      'int32',
      [
        'pointer',
        'pointer',
        'pointer',
        'pointer',
        'pointer',
        'pointer',
        'uint32',
        'pointer',
        'pointer',
      ]
    )
  );
  log('hook NtWriteFile');
})();

(function hookFlush() {
  const FlushFileBuffers = Module.findExportByName('kernel32.dll', 'FlushFileBuffers');
  if (!FlushFileBuffers) return;
  const orig = new NativeFunction(FlushFileBuffers, 'int', ['pointer']);
  Interceptor.replace(
    FlushFileBuffers,
    new NativeCallback(
      function (h) {
        if (isTracked(h)) {
          stats.flushDrop++;
          return 1;
        }
        return orig(h);
      },
      'int',
      ['pointer']
    )
  );
  log('hook FlushFileBuffers');
})();

(function hookNtFlushBuffersFile() {
  const address = Module.findExportByName('ntdll.dll', 'NtFlushBuffersFile');
  if (!address) return;
  const orig = new NativeFunction(address, 'int32', ['pointer', 'pointer']);
  Interceptor.replace(
    address,
    new NativeCallback(
      function (h, ioStatus) {
        if (isTracked(h)) {
          stats.flushDrop++;
          if (!ioStatus.isNull()) {
            try {
              ioStatus.writePointer(ptr(0));
              ioStatus.add(Process.pointerSize).writePointer(ptr(0));
            } catch (e) {
              log('flush IO_STATUS_BLOCK write failed: ' + e);
            }
          }
          return 0;
        }
        return orig(h, ioStatus);
      },
      'int32',
      ['pointer', 'pointer']
    )
  );
  log('hook NtFlushBuffersFile');
})();

(function hookClose() {
  const CloseHandle = Module.findExportByName('kernel32.dll', 'CloseHandle');
  if (!CloseHandle) return;
  Interceptor.attach(CloseHandle, {
    onEnter(args) {
      untrackHandle(args[0]);
    },
  });
})();

try {
  seedExistingHandles();
} catch (e) {
  log('seed existing handles failed: ' + e);
  emit('error', e);
}

emit('ready');
setInterval(function () {
  emit('stats');
}, 1000);

log('silent-drop loaded. Stats are aggregated by acdf-guardian.exe.');
log('state_/goals_/memories_ are NEVER tracked.');
