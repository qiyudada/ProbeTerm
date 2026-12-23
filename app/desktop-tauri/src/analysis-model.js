/**
 * Analysis detection model: problems, boot markers, and the output filter.
 *
 * Extracted from renderer.js so the pattern tables and the line-matching rules
 * can be unit tested without a DOM. The failure patterns are also required by
 * app-server.js, so this file is the one place the desktop and the HTTP
 * `/api/analysis/scan-log` endpoint agree on what a "known failure" is.
 *
 * Loaded as a plain <script> in the renderer (exposing `ProbexAnalysis`) and
 * as a CommonJS module in tests and in app-server.js.
 */
(function (root, factory) {
  if (typeof module === 'object' && module.exports) {
    module.exports = factory();
  } else {
    root.ProbexAnalysis = factory();
  }
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  // Named failures: a line matching one of these is a problem with a name and
  // an actionable hint, not just a level. Severity drives the group it lands
  // in; these are the patterns the server scan has always reported.
  const FAILURE_PATTERNS = [
    {
      patternId: 'kernel_panic',
      name: 'Kernel Panic',
      severity: 'Critical',
      regex: /kernel panic|panic\s*:\s*|oops:/i,
      hint: '保留 panic 前后日志、确认复现步骤，并提交完整串口日志。',
    },
    {
      patternId: 'reboot_loop',
      name: 'Reboot Loop',
      severity: 'High',
      regex: /rebooting|resetting system|watchdog/i,
      hint: '检查供电、看门狗、启动阶段重复位置，并截取连续两次重启日志。',
    },
    {
      patternId: 'out_of_memory',
      name: 'Out Of Memory',
      severity: 'High',
      regex: /out of memory|oom-killer|allocation failed/i,
      hint: '记录内存水位、进程列表和触发操作，必要时扩大问题时间窗。',
    },
    {
      patternId: 'modem_crash',
      name: 'MODEM Crash',
      severity: 'Critical',
      regex: /modem crash|cp crash|subsys.*restart/i,
      hint: '保留 crash 前后日志，确认 SIM/网络状态和最近 AT/API 操作。',
    },
    {
      patternId: 'registration_fail',
      name: 'Network Registration Failure',
      severity: 'Medium',
      regex: /\+creg:\s*\d,\s*(0|2|3)|\+cgreg:\s*\d,\s*(0|2|3)/i,
      hint: '检查 SIM、天线、信号强度、运营商和 APN 配置。',
    },
    {
      patternId: 'at_timeout',
      name: 'AT Timeout',
      severity: 'Medium',
      regex: /at.*timeout|command timeout|no response/i,
      hint: '确认命令发送换行、端口是否正确、模块是否忙或处于异常状态。',
    },
    {
      patternId: 'ssh_auth_failed',
      name: 'SSH Authentication Failed',
      severity: 'High',
      regex: /authentication failed|permission denied \(publickey|password\)/i,
      hint: '确认 SSH 用户名、密码/私钥、目标主机开放端口，以及主机指纹策略。',
    },
    {
      patternId: 'telnet_login_failed',
      name: 'Telnet Login Failed',
      severity: 'High',
      regex: /login incorrect|authentication failed|telnet.*timeout/i,
      hint: '确认 Telnet 账号密码、提示符配置以及服务端是否启用 Telnet 登录。',
    },
    {
      patternId: 'ftp_permission_denied',
      name: 'FTP Permission Denied',
      severity: 'Medium',
      regex: /\b550\b|(?:ftp|sftp).*(?:permission denied|login incorrect)|(?:permission denied|login incorrect).*(?:ftp|sftp)/i,
      hint: '确认 FTP/SFTP 账号目录权限、目标路径是否存在，以及服务端是否允许对应操作。',
    },
    {
      patternId: 'rdp_connection_failed',
      name: 'RDP Connection Failed',
      severity: 'High',
      regex: /rdp.*failed|nla.*failed|credssp.*(?:failed|required|error)|mstsc.*error/i,
      hint: '确认 RDP 端口连通性、NLA/CredSSP 配置、账号权限以及本地客户端是否已安装。',
    },
  ];

  // Log-level fallbacks: a line that names no known failure but still reads as
  // an error or a warning. Only the FIRST matching level is reported, so one
  // noisy line does not become three problems. A line that matched a named
  // failure above never reaches these.
  const LOG_LEVEL_PATTERNS = [
    {
      patternId: 'level_fatal',
      name: 'Fatal',
      severity: 'Critical',
      kind: 'error',
      regex: /\b(?:fatal|segmentation fault|unable to handle kernel)\b|\bBUG:/i,
    },
    {
      patternId: 'level_error',
      name: 'Error',
      severity: 'High',
      kind: 'error',
      regex: /\b(?:error|errors|failed|failure|exception|denied)\b/i,
    },
    {
      patternId: 'level_warning',
      name: 'Warning',
      severity: 'Medium',
      kind: 'warning',
      regex: /\b(?:warn|warning|deprecated|not found)\b/i,
    },
    {
      patternId: 'level_timeout',
      name: 'Timeout',
      severity: 'Medium',
      kind: 'warning',
      regex: /\btimed?\s?out\b|\btimeout\b/i,
    },
  ];

  // Boot markers. Each pattern names the stage of the boot it proves, so the
  // Markers view can say "U-Boot started at L42, kernel handoff at L88" rather
  // than listing anonymous keyword hits. `phase` is an id from BOOT_PHASES.
  const MARKER_PATTERNS = [
    {
      patternId: 'spl',
      name: 'U-Boot SPL',
      phase: 'spl',
      regex: /U-Boot SPL/i,
    },
    {
      patternId: 'uboot_banner',
      name: 'U-Boot banner',
      phase: 'uboot',
      regex: /^U-Boot \d{4}\.\d{2}/,
    },
    {
      patternId: 'uboot_dram',
      name: 'DRAM initialised',
      phase: 'uboot',
      regex: /^DRAM:\s*\d/,
    },
    {
      patternId: 'uboot_autoboot',
      name: 'Autoboot prompt',
      phase: 'uboot',
      regex: /Hit any key to stop autoboot/i,
    },
    {
      patternId: 'uboot_env',
      name: 'Environment loaded',
      phase: 'uboot',
      regex: /Loading Environment from/i,
    },
    {
      patternId: 'uboot_kernel_image',
      name: 'Kernel image loaded',
      phase: 'uboot',
      regex: /^## (?:Booting|Loading) kernel|Loading Kernel Image/i,
    },
    {
      patternId: 'uboot_fdt',
      name: 'Device tree loaded',
      phase: 'uboot',
      regex: /Loading (?:Device Tree|fdt)/i,
    },
    {
      patternId: 'kernel_handoff',
      name: 'Kernel handoff',
      phase: 'kernel',
      regex: /Starting kernel/i,
    },
    {
      patternId: 'kernel_decompress',
      name: 'Kernel decompressed',
      phase: 'kernel',
      regex: /Uncompressing Linux/i,
    },
    {
      patternId: 'kernel_version',
      name: 'Linux version',
      phase: 'kernel',
      regex: /Linux version \d+\.\d+/,
    },
    {
      patternId: 'kernel_cmdline',
      name: 'Kernel command line',
      phase: 'kernel',
      regex: /Kernel command line:/,
    },
    {
      patternId: 'kernel_memory',
      name: 'Memory layout',
      phase: 'kernel',
      regex: /Memory:\s*\d+\w*\/\d+/,
    },
    {
      patternId: 'kernel_freeing',
      name: 'Freeing unused memory',
      phase: 'kernel',
      regex: /Freeing unused kernel memory/,
    },
    {
      patternId: 'userspace_init',
      name: 'init started',
      phase: 'userspace',
      regex: /Run \/sbin\/init as init process|^init: |systemd\[1\]:/,
    },
    {
      patternId: 'userspace_login',
      name: 'Login prompt',
      phase: 'userspace',
      regex: /^\S* login:\s*$/,
    },
  ];

  // Display order and labels. A marker carries the id, never the label, so the
  // two cannot drift apart in the saved state.
  const BOOT_PHASES = [
    { id: 'spl', label: 'SPL' },
    { id: 'uboot', label: 'U-Boot' },
    { id: 'kernel', label: 'Kernel' },
    { id: 'userspace', label: 'Userspace' },
  ];

  const SEVERITY_ORDER = ['Critical', 'High', 'Medium', 'Low'];

  function toText(value) {
    return String(value == null ? '' : value);
  }

  function problemFrom(pattern, line) {
    return {
      patternId: pattern.patternId,
      name: pattern.name,
      severity: pattern.severity,
      kind: pattern.kind || (pattern.severity === 'Critical' || pattern.severity === 'High' ? 'error' : 'warning'),
      hint: pattern.hint || '',
      line,
    };
  }

  /**
   * Every problem one line produces.
   *
   * Named failures win: if `Kernel panic` matched, the line is not ALSO filed
   * as a generic `Error` — one line, one diagnosis. Generic levels stop at the
   * first match (fatal before error before warning), for the same reason.
   */
  function matchProblems(text) {
    const line = toText(text);
    if (!line) { return []; }
    const problems = [];
    for (const pattern of FAILURE_PATTERNS) {
      if (pattern.regex.test(line)) { problems.push(problemFrom(pattern, line)); }
    }
    if (problems.length) { return problems; }
    for (const pattern of LOG_LEVEL_PATTERNS) {
      if (pattern.regex.test(line)) { problems.push(problemFrom(pattern, line)); break; }
    }
    return problems;
  }

  /** Every boot marker one line proves, in table order. */
  function matchMarkers(text) {
    const line = toText(text);
    if (!line) { return []; }
    const markers = [];
    for (const pattern of MARKER_PATTERNS) {
      if (pattern.regex.test(line)) {
        markers.push({
          patternId: pattern.patternId,
          name: pattern.name,
          phase: pattern.phase,
          line,
        });
      }
    }
    return markers;
  }

  function phaseLabel(phaseId) {
    const phase = BOOT_PHASES.find((item) => item.id === phaseId);
    return phase ? phase.label : String(phaseId || '');
  }

  /**
   * Splits a filter query into terms.
   *
   *   word          include: the line must contain "word"
   *   "two words"   include: a quoted phrase stays one term
   *   -word / ⊇word exclude: the line must NOT contain it
   *
   * Quotes are honoured after the exclude marker, so `-"core dumped"` and
   * `⊇"core dumped"` both read the way they look.
   */
  function tokenizeFilter(query) {
    const source = toText(query);
    const terms = [];
    let index = 0;
    while (index < source.length) {
      while (index < source.length && /\s/.test(source[index])) { index += 1; }
      if (index >= source.length) { break; }
      let exclude = false;
      if (source[index] === '-' || source[index] === '⊇') {
        exclude = true;
        index += 1;
      }
      let text = '';
      if (source[index] === '"') {
        index += 1;
        while (index < source.length && source[index] !== '"') {
          text += source[index];
          index += 1;
        }
        // Skip the closing quote; an unterminated one simply ends the term.
        if (source[index] === '"') { index += 1; }
      } else {
        while (index < source.length && !/\s/.test(source[index])) {
          text += source[index];
          index += 1;
        }
      }
      if (text) { terms.push({ text, exclude }); }
    }
    return terms;
  }

  /**
   * Compiles a filter into `test(line)`.
   *
   * A query with only exclusions is a real filter ("everything except this"),
   * so it matches every line the exclusions let through. An empty query is not
   * a filter at all: it matches nothing, which is what keeps the idle view
   * empty instead of listing the whole session.
   */
  function compileFilter(options) {
    const settings = options || {};
    const tokens = tokenizeFilter(settings.query);
    const caseSensitive = Boolean(settings.caseSensitive);
    const regexMode = Boolean(settings.regex);
    const terms = [];
    for (const token of tokens) {
      if (regexMode) {
        let matcher;
        try {
          const expression = new RegExp(token.text, caseSensitive ? '' : 'i');
          matcher = (line) => expression.test(line);
        } catch (_) {
          return {
            terms: [],
            error: `Invalid regular expression: ${token.text}`,
            test: () => false,
          };
        }
        terms.push({ text: token.text, exclude: token.exclude, test: matcher });
      } else {
        const needle = caseSensitive ? token.text : token.text.toLowerCase();
        terms.push({
          text: token.text,
          exclude: token.exclude,
          test: (line) => (caseSensitive ? line : line.toLowerCase()).indexOf(needle) !== -1,
        });
      }
    }

    const includes = terms.filter((term) => !term.exclude);
    const excludes = terms.filter((term) => term.exclude);
    const test = (rawLine) => {
      if (!terms.length) { return false; }
      const line = toText(rawLine);
      for (const term of excludes) {
        if (term.test(line)) { return false; }
      }
      for (const term of includes) {
        if (!term.test(line)) { return false; }
      }
      return true;
    };
    return { terms, error: '', test };
  }

  function redactEventText(value) {
    return toText(value)
      .replace(/\b(Bearer\s+)\S+/gi, '$1[redacted]')
      .replace(/((?:password|passwd|pwd|token|secret|api[_-]?key|authorization)\s*["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s&,;]+)/gi, '$1[redacted]')
      .replace(/([a-z][a-z0-9+.-]*:\/\/)[^/\s@]+@/gi, '$1[redacted]@')
      .replace(/-----BEGIN [^-]*PRIVATE KEY-----[\s\S]*?(?:-----END [^-]*PRIVATE KEY-----|$)/g, '[redacted private key]');
  }

  function appEventFromNotice(value, sessionId, timestamp = new Date().toISOString()) {
    const match = /^\[(app|monitor|analysis|auto-reply|tx|ai|stderr)\]\s*([\s\S]*)$/.exec(toText(value));
    if (!match) { return null; }
    const source = match[1];
    let message = match[2];
    // Payloads belong in the terminal, never in the application event buffer.
    if (source === 'tx') { message = 'Command sent (content omitted).'; }
    if (source === 'ai') { message = 'AI command submitted (content omitted).'; }
    if (source === 'stderr') { message = 'Device process reported stderr (content omitted).'; }
    message = message
      .replace(/(AI 命令(?:写入失败|被拒绝))：[^\n]*/g, '$1 (content omitted).')
      .replace(/(marked line \d+|mark dropped[^\n]*?line \d+)[\s\S]*/, '$1 (line content omitted).')
      .replace(/Matched "[\s\S]*" [^\n]*?sent (\d+) byte\(s\)\./, 'Rule matched; sent $1 byte(s).');
    let level = 'INFO';
    if (source === 'stderr' || /\b(?:error|failed|failure|invalid|could not|unavailable)\b|失败|出错/.test(message.toLowerCase())) {
      level = 'ERROR';
    } else if (/\b(?:warn(?:ing)?|closed|disconnected|refused|denied|dropped|cancelled|no longer|retrying|stopped)\b|拒绝/.test(message.toLowerCase())) {
      level = 'WARN';
    }
    return {
      timestamp, source, level,
      sessionId: redactEventText(sessionId),
      message: redactEventText(message).replace(/[\r\n\t]+/g, ' ').slice(0, 1000),
    };
  }

  return {
    FAILURE_PATTERNS,
    LOG_LEVEL_PATTERNS,
    MARKER_PATTERNS,
    BOOT_PHASES,
    SEVERITY_ORDER,
    matchProblems,
    matchMarkers,
    phaseLabel,
    tokenizeFilter,
    compileFilter,
    redactEventText,
    appEventFromNotice,
  };
});
