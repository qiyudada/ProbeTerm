/**
 * Work Memory timeline presentation.
 *
 * Storage keeps normalized events for searching. Interactive terminals can
 * still produce one input event per key and repeated shell prompts, especially
 * in history written before input coalescing was added. This model collapses
 * only adjacent, equivalent events for display; it does not change the JSONL
 * evidence returned by search or export.
 */
(function (root, factory) {
  if (typeof module === 'object' && module.exports) {
    module.exports = factory();
  } else {
    root.ProbexWorkMemory = factory();
  }
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  function eventText(event) {
    return String(event?.text == null ? '' : event.text);
  }

  function isInputDelimiter(event) {
    return event?.source === 'human'
      && event?.kind === 'input'
      && /^[\r\n]+$/.test(eventText(event));
  }

  function isSingleKey(event) {
    const text = eventText(event);
    return event?.source === 'human'
      && event?.kind === 'input'
      && Array.from(text).length === 1
      && !/[\r\n\x00-\x1f\x7f]/.test(text);
  }

  function sameStream(left, right) {
    return left?.sessionId === right?.sessionId
      && left?.channel === right?.channel
      && left?.endpoint === right?.endpoint
      && left?.source === right?.source
      && left?.kind === right?.kind
      && left?.actor === right?.actor;
  }

  function sameEvent(left, right) {
    return sameStream(left, right) && eventText(left) === eventText(right);
  }

  function isConnectEvent(event) {
    return event?.source === 'app'
      && event?.kind === 'connect'
      && eventText(event) === 'session connected';
  }

  function sameLifecycleTarget(left, right) {
    return left?.channel === right?.channel
      && left?.endpoint === right?.endpoint
      && left?.source === right?.source
      && left?.kind === right?.kind
      && left?.actor === right?.actor
      && eventText(left) === eventText(right);
  }

  // A reconnect storm can create a new session id every few seconds. Group it
  // for presentation while leaving every raw JSONL event available to search
  // and export. A quiet gap starts a new group.
  function reconnectBurstContinues(previous, next) {
    const before = Date.parse(previous?.lastTs || previous?.ts || '');
    const after = Date.parse(next?.ts || '');
    return Number.isFinite(before)
      && Number.isFinite(after)
      && after >= before
      && after - before <= 60000;
  }

  function groupTimeline(events) {
    const grouped = [];
    let previousRaw = null;
    for (const event of Array.isArray(events) ? events : []) {
      const text = eventText(event);
      if (isInputDelimiter(event) || !text || (!isSingleKey(event) && !text.trim())) {
        previousRaw = event;
        continue;
      }

      const last = grouped[grouped.length - 1];
      if (isSingleKey(event) && isSingleKey(previousRaw) && sameStream(previousRaw, event)
          && last?._mergedKeys && sameStream(last, event)) {
        last.text += text;
        last.groupedKeys += 1;
        last.lastTs = event.ts || last.lastTs;
        previousRaw = event;
        continue;
      }

      if (last && sameEvent(last, event)) {
        last.groupCount += 1;
        last.lastTs = event.ts || last.lastTs;
        previousRaw = event;
        continue;
      }

      if (last && isConnectEvent(last) && isConnectEvent(event)
          && sameLifecycleTarget(last, event) && reconnectBurstContinues(last, event)) {
        last.groupCount += 1;
        last.lastTs = event.ts || last.lastTs;
        previousRaw = event;
        continue;
      }

      const next = {
        ...event,
        text,
        groupCount: 1,
        groupedKeys: isSingleKey(event) ? 1 : 0,
        lastTs: event.ts || '',
      };
      if (next.groupedKeys) next._mergedKeys = true;
      grouped.push(next);
      previousRaw = event;
    }
    return grouped;
  }

  return { groupTimeline };
});
