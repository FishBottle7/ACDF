/**
 * ACDF safe observer for the WorkBuddy logs INSERT path.
 *
 * This script never replaces a file API. It locates the current
 * insert_logs monomorphization from the SQL literal, then observes the value
 * passed as estimated_bytes for each row before SQLite executes the statement.
 * It also passively counts successful NT write/flush submissions and mapped
 * views for logs_N.sqlite, -wal, and -shm handles. No hook changes arguments,
 * return values, buffers, handles, or file offsets. A changed or ambiguous
 * binary is rejected instead of guessed.
 */

'use strict';

const INSERT_PREFIX =
  'INSERT INTO logs (ts, ts_nanos, level, target, feedback_log_body, thread_id, process_uuid, module_path, file, line, estimated_bytes) ';
const MAX_ROW_BYTES = 0x40000000;
const MAX_SAFE = Number.MAX_SAFE_INTEGER;
const FILE_TYPE_DISK = 1;
const SYSTEM_EXTENDED_HANDLE_INFORMATION = 64;
const trackedLogHandles = new Map();
const trackedLogSections = new Set();
const stats = {
  observedEntries: 0,
  observedBytes: 0,
  logHandleDiscoveries: 0,
  logWriteCalls: 0,
  logWriteBytes: 0,
  logFlushCalls: 0,
  logMappedViews: 0,
  startedAt: Date.now(),
  hookAddress: null,
};

function log(message) {
  console.log('[acdf-observe] ' + message);
}

function emit(kind, error) {
  const event = {
    type: kind,
    pid: Process.id,
    observedEntries: stats.observedEntries,
    observedBytes: stats.observedBytes,
    logHandleDiscoveries: stats.logHandleDiscoveries,
    trackedLogHandles: trackedLogHandles.size,
    logWriteCalls: stats.logWriteCalls,
    logWriteBytes: stats.logWriteBytes,
    logFlushCalls: stats.logFlushCalls,
    logMappedViews: stats.logMappedViews,
    observer: 'sqlite-log-insert-v1',
    hookAddress: stats.hookAddress,
    seconds: +((Date.now() - stats.startedAt) / 1000).toFixed(1),
  };
  if (error) event.error = String(error);
  console.log('ACDF_EVENT ' + JSON.stringify(event));
}

function asciiPattern(value) {
  return Array.from(value)
    .map((character) => ('0' + character.charCodeAt(0).toString(16)).slice(-2))
    .join(' ');
}

function findQueryLiteral(module) {
  const matches = Memory.scanSync(module.base, module.size, asciiPattern(INSERT_PREFIX));
  if (matches.length !== 1) {
    throw new Error('expected one logs INSERT literal, found ' + matches.length);
  }
  return matches[0].address;
}

function executableRanges(module) {
  const moduleEnd = module.base.add(module.size);
  return Process.enumerateRanges({ protection: 'r-x', coalesce: true }).filter((range) => {
    return range.base.compare(module.base) >= 0 && range.base.compare(moduleEnd) < 0;
  });
}

function findQueryXrefs(module, target) {
  const xrefs = [];
  for (const range of executableRanges(module)) {
    const matches = Memory.scanSync(range.base, range.size, '48 8d 15');
    for (const match of matches) {
      const address = match.address;
      const displacement = address.add(3).readS32();
      if (address.add(7 + displacement).equals(target)) xrefs.push(address);
    }
  }
  return xrefs;
}

function directCallsAfter(address, instructionLimit) {
  const calls = [];
  let cursor = address;
  for (let i = 0; i < instructionLimit; i++) {
    const instruction = Instruction.parse(cursor);
    if (instruction.mnemonic === 'ret' || instruction.mnemonic === 'jmp') break;
    if (cursor.readU8() === 0xe8) {
      const displacement = cursor.add(1).readS32();
      calls.push(cursor.add(5 + displacement));
    }
    cursor = cursor.add(instruction.size);
  }
  return calls;
}

function findEstimateSite(pushValues) {
  const matches = Memory.scanSync(
    pushValues,
    0x1000,
    '48 89 d9 4c 89 e2 e8'
  );
  if (matches.length !== 1) {
    throw new Error('expected one estimated_bytes bind site, found ' + matches.length);
  }
  return matches[0].address;
}

function safeNumber(pointer) {
  const value = Number.parseInt(pointer.toString(), 16);
  if (!Number.isSafeInteger(value) || value < 0 || value > MAX_ROW_BYTES) return null;
  return value;
}

function saturatingAdd(current, value) {
  return Math.min(MAX_SAFE, current + value);
}

function isValidHandle(handle) {
  return !handle.isNull() && handle.toInt32() !== -1;
}

function handleKey(handle) {
  return handle.toString();
}

function isNtSuccess(status) {
  return status.toInt32() >= 0;
}

function pathLooksLikeCodexLog(path) {
  if (!path) return false;
  const normalized = path.replace(/\//g, '\\').toLowerCase();
  return /(^|\\)logs_\d+\.sqlite(?:-(?:wal|shm))?$/.test(normalized);
}

function trackLogHandle(handle, path) {
  if (!isValidHandle(handle) || !pathLooksLikeCodexLog(path)) return false;
  const key = handleKey(handle);
  if (trackedLogHandles.has(key)) return true;
  trackedLogHandles.set(key, path);
  stats.logHandleDiscoveries = saturatingAdd(stats.logHandleDiscoveries, 1);
  return true;
}

function untrackHandle(handle) {
  if (!isValidHandle(handle)) return;
  const key = handleKey(handle);
  trackedLogHandles.delete(key);
  trackedLogSections.delete(key);
}

function isTrackedLogHandle(handle) {
  return isValidHandle(handle) && trackedLogHandles.has(handleKey(handle));
}

function requireExport(moduleName, symbol) {
  const address = Module.findExportByName(moduleName, symbol);
  if (address === null) throw new Error(symbol + ' export not found');
  return address;
}

function installIoObserver() {
  const NtQuerySystemInformation = new NativeFunction(
    requireExport('ntdll.dll', 'NtQuerySystemInformation'),
    'int32',
    ['uint32', 'pointer', 'uint32', 'pointer']
  );
  const GetFileType = new NativeFunction(
    requireExport('kernel32.dll', 'GetFileType'),
    'uint32',
    ['pointer']
  );
  const GetFinalPathNameByHandleW = new NativeFunction(
    requireExport('kernel32.dll', 'GetFinalPathNameByHandleW'),
    'uint32',
    ['pointer', 'pointer', 'uint32', 'uint32']
  );

  function resolvedPath(handle, buffer) {
    if (!isValidHandle(handle) || GetFileType(handle) !== FILE_TYPE_DISK) return null;
    const pathBuffer = buffer || Memory.alloc(32768 * 2);
    const length = GetFinalPathNameByHandleW(handle, pathBuffer, 32768, 0);
    if (length === 0 || length >= 32768) return null;
    return pathBuffer.readUtf16String(length);
  }

  function trackResolvedHandle(handle) {
    try {
      const path = resolvedPath(handle, null);
      return path !== null && trackLogHandle(handle, path);
    } catch (_) {
      return false;
    }
  }

  function seedExistingHandles() {
    let size = 1024 * 1024;
    let table = null;
    for (let attempt = 0; attempt < 8; attempt++) {
      const buffer = Memory.alloc(size);
      const needed = Memory.alloc(4);
      const status = NtQuerySystemInformation(
        SYSTEM_EXTENDED_HANDLE_INFORMATION,
        buffer,
        size,
        needed
      );
      if (status === 0) {
        table = buffer;
        break;
      }
      const requested = needed.readU32();
      size = Math.max(size * 2, requested + 65536);
      if (size > 64 * 1024 * 1024) break;
    }
    if (table === null) {
      throw new Error('NtQuerySystemInformation(handles) failed');
    }

    const pointerSize = Process.pointerSize;
    const headerSize = pointerSize * 2;
    const entrySize = pointerSize === 8 ? 40 : 28;
    const reported = pointerSize === 8 ? table.readU64().toNumber() : table.readU32();
    const count = Math.min(reported, Math.floor((size - headerSize) / entrySize));
    const pathBuffer = Memory.alloc(32768 * 2);
    let seeded = 0;
    for (let i = 0; i < count; i++) {
      const entry = table.add(headerSize + i * entrySize);
      const pid = entry.add(pointerSize).readPointer().toUInt32();
      if (pid !== Process.id) continue;
      const handle = entry.add(pointerSize * 2).readPointer();
      try {
        const path = resolvedPath(handle, pathBuffer);
        if (path !== null && trackLogHandle(handle, path)) seeded++;
      } catch (_) {
        // Not a usable disk-file handle.
      }
    }
    return seeded;
  }

  Interceptor.attach(requireExport('ntdll.dll', 'NtCreateFile'), {
    onEnter(args) {
      this.outputHandle = args[0];
    },
    onLeave(result) {
      if (!isNtSuccess(result) || this.outputHandle.isNull()) return;
      try {
        trackResolvedHandle(this.outputHandle.readPointer());
      } catch (_) {
        // The handle may already have been closed by an unusual caller.
      }
    },
  });

  Interceptor.attach(requireExport('ntdll.dll', 'NtWriteFile'), {
    onEnter(args) {
      this.isLogWrite = isTrackedLogHandle(args[0]);
      this.length = this.isLogWrite ? args[6].toUInt32() : 0;
    },
    onLeave(result) {
      if (!this.isLogWrite || !isNtSuccess(result)) return;
      stats.logWriteCalls = saturatingAdd(stats.logWriteCalls, 1);
      stats.logWriteBytes = saturatingAdd(stats.logWriteBytes, this.length);
    },
  });

  const NtWriteFileGather = Module.findExportByName('ntdll.dll', 'NtWriteFileGather');
  if (NtWriteFileGather !== null) {
    Interceptor.attach(NtWriteFileGather, {
      onEnter(args) {
        this.isLogWrite = isTrackedLogHandle(args[0]);
        this.length = this.isLogWrite ? args[6].toUInt32() : 0;
      },
      onLeave(result) {
        if (!this.isLogWrite || !isNtSuccess(result)) return;
        stats.logWriteCalls = saturatingAdd(stats.logWriteCalls, 1);
        stats.logWriteBytes = saturatingAdd(stats.logWriteBytes, this.length);
      },
    });
  }

  Interceptor.attach(requireExport('ntdll.dll', 'NtFlushBuffersFile'), {
    onEnter(args) {
      this.isLogFlush = isTrackedLogHandle(args[0]);
    },
    onLeave(result) {
      if (this.isLogFlush && isNtSuccess(result)) {
        stats.logFlushCalls = saturatingAdd(stats.logFlushCalls, 1);
      }
    },
  });

  Interceptor.attach(requireExport('ntdll.dll', 'NtCreateSection'), {
    onEnter(args) {
      this.outputSection = args[0];
      this.isLogSection = isTrackedLogHandle(args[6]);
    },
    onLeave(result) {
      if (!this.isLogSection || !isNtSuccess(result) || this.outputSection.isNull()) return;
      try {
        const section = this.outputSection.readPointer();
        if (isValidHandle(section)) trackedLogSections.add(handleKey(section));
      } catch (_) {
        // Ignore an invalid output handle.
      }
    },
  });

  Interceptor.attach(requireExport('ntdll.dll', 'NtMapViewOfSection'), {
    onEnter(args) {
      this.isLogMapping =
        isValidHandle(args[0]) && trackedLogSections.has(handleKey(args[0]));
    },
    onLeave(result) {
      if (this.isLogMapping && isNtSuccess(result)) {
        stats.logMappedViews = saturatingAdd(stats.logMappedViews, 1);
      }
    },
  });

  Interceptor.attach(requireExport('ntdll.dll', 'NtClose'), {
    onEnter(args) {
      untrackHandle(args[0]);
    },
  });

  const seeded = seedExistingHandles();
  log('I/O observer ready seeded_log_handles=' + seeded);
}

function installObserver() {
  const module = Process.mainModule;
  const query = findQueryLiteral(module);
  const xrefs = findQueryXrefs(module, query);
  if (xrefs.length !== 1) {
    throw new Error('expected one logs INSERT code reference, found ' + xrefs.length);
  }
  const calls = directCallsAfter(xrefs[0], 48);
  if (calls.length < 2) throw new Error('logs INSERT builder call chain not found');
  const pushValues = calls[1];
  const estimateSite = findEstimateSite(pushValues);

  Interceptor.attach(estimateSite, {
    onEnter() {
      const rowBytes = safeNumber(this.context.r12);
      if (rowBytes === null) {
        emit('error', 'estimated_bytes register outside accepted range');
        return;
      }
      stats.observedEntries += 1;
      stats.observedBytes = Math.min(MAX_SAFE, stats.observedBytes + rowBytes);
    },
  });
  installIoObserver();
  stats.hookAddress = estimateSite.toString();
  log(
    'observer ready query=' + query +
      ' xref=' + xrefs[0] +
      ' push_values=' + pushValues +
      ' estimate_site=' + estimateSite
  );
  emit('ready');
}

try {
  installObserver();
  setInterval(function () {
    emit('stats');
  }, 1000);
} catch (error) {
  log('observer refused: ' + error);
  emit('error', error);
  throw error;
}
