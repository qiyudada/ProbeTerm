/**
 * Agent access model: how the Assistant panel describes external agents and
 * what they did to a port.
 *
 * Kept free of the DOM so the wording, the ordering rules and the plain-text
 * export can be unit tested. Loaded as a plain <script> in the renderer
 * (exposing `ProbexAgentAccess`) and as a CommonJS module in tests.
 */
(function (root, factory) {
  if (typeof module === 'object' && module.exports) {
    module.exports = factory();
  } else {
    root.ProbexAgentAccess = factory();
  }
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  /** Entries kept in the panel; the audit trail on disk keeps the rest. */
  const MAX_ENTRIES = 1000;
  /** A call this recent counts as the agent being active right now. */
  const ACTIVE_WINDOW_MS = 60 * 1000;

  const STOP_REASONS = {
    quiet: 'ended after the reply went quiet',
    timeout: 'timed out',
    until_pattern: 'pattern matched',
    max_bytes: 'byte limit reached',
    not_requested: 'reply not read',
    write_failed: 'write failed',
  };

  const DENY_REASONS = {
    user_denied: 'you denied it',
    timeout: 'confirmation timed out',
    attachment_detached: 'access revoked',
    attachment_expired: 'access expired',
    server_stopped: 'ProbeTerm closed',
    agent_ended: 'task ended',
    stopped_by_user: 'task stopped',
    mode_changed: 'access changed to read-only',
    scope_changed: 'port access changed',
  };

  const DETACH_REASONS = {
    detached: 'you revoked access',
    expired: 'access expired',
    server_stopped: 'ProbeTerm closed',
    config_missing: 'config file unreadable',
    disconnect: 'serial port disconnected',
    deleted: 'session deleted',
    tunnel_closed: 'the SSH session carrying the tunnel ended',
  };

  const RISK_LABELS = {
    flash: 'flash write',
    reboot: 'reboot',
    destructive: 'destructive',
  };

  function isExternalAgentId(agentId) {
    return /^atc_/.test(String(agentId || ''));
  }

  function agentName(agentId, labels) {
    const id = String(agentId || '');
    if (labels && labels[id]) return labels[id];
    if (/^agt_/.test(id)) return 'Built-in AI';
    return id || 'agent';
  }

  function formatBytes(count) {
    const n = Number(count) || 0;
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / 1024 / 1024).toFixed(1)} MB`;
  }

  function formatDuration(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n < 0) return '';
    return n < 1000 ? `${Math.round(n)} ms` : `${(n / 1000).toFixed(1)} s`;
  }

  function accessWord(mode) {
    return mode === 'write' ? 'read + write' : 'read-only';
  }

  /** `COM5`, or `COM5 (image A)` when the user noted what the port is. */
  function portLabel(entry, portOf, noteOf) {
    let port = entry.port ? String(entry.port) : '';
    if (!port && entry.sessionId && typeof portOf === 'function') port = portOf(entry.sessionId) || '';
    const note = entry.sessionId && typeof noteOf === 'function' ? noteOf(entry.sessionId) : '';
    return port && note ? `${port} (${note})` : port;
  }

  /**
   * One activity entry as a log row.
   *
   * `tone` drives colour only (`info`, `ok`, `warn`, `error`); the words carry
   * the meaning, so a denied command never reads as a success.
   */
  function describeActivity(entry, context = {}) {
    const agentId = entry.agentId || entry.attachId || '';
    const who = agentName(agentId, context.labels);
    const port = portLabel(entry, context.portOf, context.noteOf);
    const where = port ? ` · ${port}` : '';
    const row = {
      seq: entry.seq,
      ts: entry.ts,
      type: entry.type,
      agentId,
      who,
      port,
      tone: 'info',
      title: '',
      detail: '',
      body: '',
    };
    switch (entry.type) {
      case 'agent.attached': {
        const ports = Array.isArray(entry.ports) ? entry.ports.filter(Boolean).join(', ') : '';
        const remote = entry.remote ? ` · remote (port ${entry.remote.port})` : '';
        row.title = `Authorised · ${accessWord(entry.mode)}`;
        row.detail = `${ports || port || 'serial'}${remote}`;
        break;
      }
      case 'agent.detached': {
        row.title = 'Access ended';
        row.detail = DETACH_REASONS[entry.reason] || String(entry.reason || '');
        row.tone = entry.reason === 'detached' ? 'info' : 'warn';
        break;
      }
      case 'agent.mode_changed': {
        row.title = `Access changed · ${accessWord(entry.mode)}`;
        row.detail = 'Same link, checked again on the next call';
        break;
      }
      case 'agent.extended': {
        const until = entry.expiresAt ? new Date(entry.expiresAt) : null;
        row.title = 'Access extended';
        row.detail = until && !Number.isNaN(until.getTime())
          ? `Until ${until.toLocaleString()} · same link, no new hand-over`
          : 'Same link, no new hand-over';
        break;
      }
      case 'agent.scope_changed': {
        const ports = Array.isArray(entry.ports) ? entry.ports.filter(Boolean).join(', ') : '';
        const added = Array.isArray(entry.addedSessionIds) ? entry.addedSessionIds.length : 0;
        const removed = Array.isArray(entry.removedSessionIds) ? entry.removedSessionIds.length : 0;
        const change = [added ? `added ${added}` : '', removed ? `removed ${removed}` : '']
          .filter(Boolean).join(', ');
        row.title = 'Port access changed';
        row.detail = `${ports || 'serial'}${change ? ` · ${change}` : ''} · same link`;
        break;
      }
      case 'agent.command': {
        row.title = `Sent${where}`;
        row.body = String(entry.command || '');
        if (entry.risk) {
          row.detail = `Dangerous: ${RISK_LABELS[entry.risk] || entry.risk}, confirmed`;
          row.tone = 'warn';
        }
        break;
      }
      case 'agent.command_result': {
        const parts = [`Received ${formatBytes(entry.responseBytes)}`];
        const took = formatDuration(entry.elapsedMs);
        if (took) parts.push(took);
        parts.push(STOP_REASONS[entry.stoppedBy] || String(entry.stoppedBy || ''));
        row.title = `Reply${where}`;
        row.detail = parts.filter(Boolean).join(' · ');
        row.body = String(entry.response || '');
        row.tone = 'ok';
        break;
      }
      case 'agent.command_denied': {
        row.title = `Not run${where}`;
        row.detail = DENY_REASONS[entry.reason] || String(entry.reason || 'not approved');
        row.body = String(entry.command || '');
        row.tone = 'warn';
        break;
      }
      case 'agent.command_failed': {
        row.title = `Write failed${where}`;
        row.detail = String(entry.message || '');
        row.body = String(entry.command || '');
        row.tone = 'error';
        break;
      }
      case 'agent.confirm_request': {
        row.title = `Asked to confirm${where}`;
        row.detail = RISK_LABELS[entry.risk] ? `Dangerous: ${RISK_LABELS[entry.risk]}` : 'Dangerous command';
        row.body = String(entry.command || '');
        row.tone = 'warn';
        break;
      }
      case 'agent.confirm_closed': {
        row.title = `Confirmation closed${where}`;
        row.detail = DENY_REASONS[entry.reason] || String(entry.reason || '');
        row.tone = 'warn';
        break;
      }
      case 'agent.capture': {
        const parts = [formatBytes(entry.bytes)];
        const took = formatDuration(entry.elapsedMs);
        if (took) parts.push(took);
        parts.push(STOP_REASONS[entry.stoppedBy] || String(entry.stoppedBy || ''));
        row.title = `Watched log${where}`;
        row.detail = parts.filter(Boolean).join(' · ');
        if (entry.untilPattern) row.body = `Waiting for: ${entry.untilPattern}`;
        break;
      }
      case 'agent.session_read': {
        row.title = `Read session${where}`;
        row.detail = `Log tail ${formatBytes(entry.tailBytes)} / ${entry.tailLines || 0} lines, ${formatBytes(entry.logBytes)} total`;
        break;
      }
      default:
        row.title = String(entry.type || '');
    }
    return row;
  }

  /**
   * Fold new entries into the list: ordered by `seq`, duplicates dropped (the
   * initial fetch and the live stream overlap), bounded to MAX_ENTRIES.
   */
  function mergeEntries(current, incoming) {
    const seen = new Set(current.map((entry) => entry.seq));
    const merged = current.slice();
    for (const entry of incoming) {
      if (typeof entry.seq !== 'number' || seen.has(entry.seq)) continue;
      seen.add(entry.seq);
      merged.push(entry);
    }
    merged.sort((a, b) => a.seq - b.seq);
    return merged.length > MAX_ENTRIES ? merged.slice(merged.length - MAX_ENTRIES) : merged;
  }

  function clockTime(ts) {
    const date = new Date(ts);
    if (Number.isNaN(date.getTime())) return '';
    const pad = (n) => String(n).padStart(2, '0');
    return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  }

  function indentBody(body) {
    return body.replace(/\r?\n$/, '').split(/\r?\n/).map((l) => `    ${l}`).join('\n');
  }

  /** The log as plain text, one block per entry, for copy and save. */
  function entriesToText(entries, context = {}) {
    return entries
      .map((entry) => {
        const row = describeActivity(entry, context);
        const head = [row.ts || '', row.who, row.title, row.detail].filter(Boolean).join(' | ');
        return row.body ? `${head}\n${indentBody(row.body)}` : head;
      })
      .join('\n');
  }

  /**
   * One entry as it reads in the AI Trace: clock time, who, what, and the
   * command or reply indented beneath, so the whole run reads top to bottom.
   */
  function traceText(entry, context = {}) {
    const row = describeActivity(entry, context);
    const head = [`[agent ${clockTime(row.ts) || '--:--:--'}]`, row.who, row.title, row.detail]
      .filter(Boolean)
      .join(' · ');
    return row.body ? `${head}\n${indentBody(row.body)}` : head;
  }

  /**
   * Where an attachment is in its life, from facts only: a configuration that
   * was generated is not a connection, so "waiting" stays until a call arrives.
   */
  function describeAttachment(attachment, now = Date.now()) {
    const calls = Number(attachment.toolCalls || 0);
    const expires = attachment.expiresAt ? Date.parse(attachment.expiresAt) : NaN;
    const remaining = Number.isFinite(expires) ? Math.max(0, Math.round((expires - now) / 60000)) : null;
    let state = 'waiting';
    let text = 'Waiting for the first call';
    if (calls > 0) {
      const last = attachment.lastUsedAt ? Date.parse(attachment.lastUsedAt) : NaN;
      const age = Number.isFinite(last) ? Math.max(0, now - last) : Infinity;
      if (age <= ACTIVE_WINDOW_MS) {
        state = 'active';
        text = `Active · called ${Math.max(1, Math.round(age / 1000))} s ago`;
      } else {
        state = 'idle';
        text = Number.isFinite(age)
          ? `Idle · last call ${Math.max(1, Math.round(age / 60000))} min ago`
          : 'Idle';
      }
    }
    return { state, text, calls, remainingMinutes: remaining };
  }

  /**
   * Serial sessions that can be authorised, current one first and preselected.
   * Other ports stay unchecked: switching tabs must never widen what an agent
   * can reach.
   */
  function sessionChoices(sessions, currentId) {
    const serial = (sessions || []).filter((s) => s.type === 'serial' && s.state === 'connected');
    return serial
      .map((s) => ({
        sessionId: s.sessionId,
        port: s.port || s.sessionId,
        baudrate: s.baudrate || null,
        isCurrent: s.sessionId === currentId,
      }))
      .sort((a, b) => Number(b.isCurrent) - Number(a.isCurrent));
  }

  /**
   * SSH sessions that can carry the automatic tunnel: connected ones only,
   * labelled the way the user typed the login.
   */
  function sshChoices(sessions) {
    return (sessions || [])
      .filter((s) => s.type === 'ssh' && s.state === 'connected')
      .map((s) => {
        const host = s.host || s.sessionId;
        const login = s.username ? `${s.username}@${host}` : host;
        const port = s.sshPort && Number(s.sshPort) !== 22 ? `:${s.sshPort}` : '';
        return { sessionId: s.sessionId, label: `${login}${port}` };
      });
  }

  /** Request body for POST /api/mcp/attach from the form's values. */
  function buildAttachRequest(form) {
    const selected = (form.sessionIds || []).filter(Boolean);
    const portNotes = {};
    for (const id of selected) {
      const note = String((form.notes || {})[id] || '').trim();
      if (note) portNotes[id] = note;
    }
    const body = {
      sessionId: selected[0] || '',
      sessionIds: selected,
      mode: form.mode === 'write' ? 'write' : 'read',
      label: String(form.label || '').trim(),
      ttlMinutes: Number(form.ttlMinutes) || 120,
      language: String(form.language || '').toLowerCase().startsWith('zh') ? 'zh' : 'en',
    };
    if (typeof form.memoryAccess === 'boolean') body.memoryAccess = form.memoryAccess;
    if (form.approvalPolicy === 'all_writes' || form.approvalPolicy === 'dangerous_only') {
      body.approvalPolicy = form.approvalPolicy;
    }
    if (Object.keys(portNotes).length) body.portNotes = portNotes;
    if (form.where === 'remote') {
      // With an SSH session ProbeTerm opens the tunnel itself; the manual
      // `ssh -R` route stays for hosts ProbeTerm has no session to.
      const sshSessionId = String(form.sshSessionId || '').trim();
      body.remote = sshSessionId
        ? { enabled: true, sshSessionId, port: Number(form.remotePort) || undefined }
        : {
          enabled: true,
          port: Number(form.remotePort) || undefined,
          sshHost: String(form.remoteHost || '').trim() || undefined,
        };
    }
    return body;
  }

  /** Request body for PATCH /api/mcp/attach/{id}: replace its port scope. */
  function buildScopeUpdateRequest(form) {
    const selected = (form.sessionIds || []).filter(Boolean);
    const portNotes = {};
    for (const id of selected) {
      const note = String((form.notes || {})[id] || '').trim();
      if (note) portNotes[id] = note;
    }
    const body = { sessionIds: selected, portNotes };
    if (typeof form.memoryAccess === 'boolean') body.memoryAccess = form.memoryAccess;
    if (form.approvalPolicy === 'all_writes' || form.approvalPolicy === 'dangerous_only') {
      body.approvalPolicy = form.approvalPolicy;
    }
    const label = String(form.label || '').trim();
    if (label) body.label = label;
    return body;
  }

  /**
   * The copy-paste steps for a freshly generated attachment. The hand-over
   * text is the whole job on the agent's side: pasted into the agent, it has
   * the agent connect itself. Only a manual tunnel needs a step on Windows
   * first; the rest are alternatives for agents that cannot run commands.
   */
  function setupSteps(result) {
    const links = result.links || {};
    const remote = result.remote;
    const tunnel = remote && !remote.automatic ? remote : null;
    const steps = [];
    if (tunnel) {
      steps.push({
        id: 'tunnel',
        title: 'On Windows, open the SSH reverse tunnel (once; skip if already done)',
        text: `# Command line\n${tunnel.sshCommand}\n\n# Or add to ~/.ssh/config on Windows (opened with VS Code Remote SSH)\n${tunnel.sshConfig}`,
      });
    }
    if (links.guideUrl) {
      const text = `Use ProbeTerm for this task. Read this setup URL first and follow it:\n${links.guideUrl}`;
      steps.push({ id: 'link', title: 'Send this one setup prompt to the agent', text, primary: true });
    } else if (links.prompt) {
      steps.push({ id: 'prompt', title: 'Send this sentence to the agent (it reads the link and follows it)', text: links.prompt, primary: true });
    }
    if (links.handover) {
      steps.push({ id: 'handover', title: 'Full troubleshooting prompt', text: links.handover });
    }
    if (links.mcpAddCommand) {
      steps.push({ id: 'mcp', title: 'Alternative: register the MCP server yourself', text: links.mcpAddCommand });
    }
    if (!remote && result.command) {
      steps.push({ id: 'launch', title: 'Or start Claude Code here with the stdio command', text: result.command });
    }
    if (tunnel) {
      steps.push({ id: 'verify', title: 'Check the tunnel on Linux (optional)', text: tunnel.verifyCommand });
    }
    return steps.map((step, index) => ({ ...step, title: `${index + 1}. ${step.title}` }));
  }

  /**
   * One line on the automatic tunnel, or null when there is none. The check
   * ran on the Linux host itself, so "ok" means the agent can reach ProbeTerm.
   */
  function tunnelStatus(result) {
    const automatic = result?.remote?.automatic;
    if (!automatic) return null;
    const where = `127.0.0.1:${automatic.port} on ${automatic.host || 'Linux'}`;
    const check = result.tunnelCheck?.status;
    if (check === 'ok') {
      return { tone: 'ok', text: `Tunnel ready: ${where}, verified from Linux. Keep that SSH session connected; closing it revokes access.` };
    }
    if (check === 'failed') {
      return { tone: 'error', text: `Tunnel opened: ${where}, but it is not reachable from Linux. Check that the server allows forwarding (sshd: AllowTcpForwarding).` };
    }
    return { tone: 'ok', text: `Tunnel ready: ${where}. Keep that SSH session connected; closing it revokes access.` };
  }

  return {
    MAX_ENTRIES,
    ACTIVE_WINDOW_MS,
    isExternalAgentId,
    agentName,
    formatBytes,
    describeActivity,
    mergeEntries,
    clockTime,
    entriesToText,
    traceText,
    describeAttachment,
    sessionChoices,
    sshChoices,
    buildAttachRequest,
    buildScopeUpdateRequest,
    setupSteps,
    tunnelStatus,
  };
});
