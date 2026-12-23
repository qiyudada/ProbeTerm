const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

// A module that is on the bus but exposes no tty (network-only USB composition,
// or no driver bound) used to be invisible in both the session picker and the
// USB page's device list. These tests pin that it is shown, with its reason,
// and that every interface's tty is attributed to the module that owns it.

const DEVICES = [
  {
    id: '3-4.1', label: 'EC200A-CNAA', usb_path: '3-4.1', vid_pid: '2c7c:6005', status: 'serial',
    tty: ['ttyUSB1'],
    interfaces: [
      { id: '3-4.1:1.0', number: 0, driver: 'rndis_host', net: ['enx1e07'], role_label: '数据通道', role_confidence: 'high' },
      { id: '3-4.1:1.2', number: 2, driver: 'option', tty: ['ttyUSB1'], role_label: '诊断口（DM）', role_confidence: 'high' },
    ],
  },
  {
    id: '3-4.2', label: 'RG620UA-EU', usb_path: '3-4.2', vid_pid: '2c7c:0900', status: 'no-serial',
    net: ['enx5ae7'], hint: '当前 USB 组合只暴露网络接口 cdc_ncm',
    interfaces: [{ id: '3-4.2:1.0', number: 0, driver: 'cdc_ncm', net: ['enx5ae7'] }],
  },
  { id: '3-1', label: 'Mouse', usb_path: '3-1', status: 'other', interfaces: [] },
];

function boot() {
  const probe = bootRenderer();
  probe.sandbox.__devices = DEVICES;
  probe.read('usbTreeState()');
  probe.read('els.usbTreeList = { innerHTML: "", setAttribute() {}, classList: { toggle() {} } }');
  return probe;
}

test('the device view groups ports under their module and explains a port-less one', () => {
  const probe = boot();
  try {
    probe.read('state.usbTree = { hosts: [], devices: __devices }');
    probe.read('renderUsbDevices(state.usbTree)');
    const html = probe.read('els.usbTreeList.innerHTML');

    // ttyUSB1 sits inside the EC200A card, not in the RG620UA one before it.
    const ec200 = html.slice(html.indexOf('data-usb-node="3-4.1"'));
    assert.match(ec200, /data-usb-open="ttyUSB1"/);
    assert.doesNotMatch(html.slice(0, html.indexOf('data-usb-node="3-4.1"')), /ttyUSB1/);
    assert.match(html, /RG620UA-EU/);
    assert.match(html, /This USB composition exposes only network interfaces \(cdc_ncm\)/);
    assert.match(html, /enx5ae7/);
    // The port-less module is listed before the serial ones, and unrelated
    // devices stay collapsed until asked for.
    assert.ok(html.indexOf('RG620UA-EU') < html.indexOf('EC200A-CNAA'));
    assert.doesNotMatch(html, /data-usb-node="3-1"/);

    probe.read('state.usbTreeFilterText = "ttyusb1"; renderUsbDevices(state.usbTree)');
    const filtered = probe.read('els.usbTreeList.innerHTML');
    assert.match(filtered, /EC200A-CNAA/);
    assert.doesNotMatch(filtered, /RG620UA-EU/);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('the new-session picker lists attached modules that have no serial port', () => {
  const probe = boot();
  try {
    probe.sandbox.__portless = DEVICES.filter((entry) => entry.status === 'no-serial');
    probe.read('nsModal.portList = { innerHTML: "", children: [], appendChild(c) { this.children.push(c); } }');
    probe.read('nsModal.ports = []; nsModal.groups = []; nsModal.devicesWithoutPorts = __portless');
    // Only this call gets plain-object elements; the boot path keeps its stubs.
    probe.read(`(() => {
      const original = document.createElement;
      document.createElement = () => ({ className: '', innerHTML: '', setAttribute() {}, addEventListener() {} });
      try { renderModalPorts(); } finally { document.createElement = original; }
    })()`);

    assert.match(probe.read('nsModal.portList.innerHTML'), /No serial ports detected/);
    const rendered = probe.read('nsModal.portList.children.map((c) => c.className + " " + c.innerHTML).join("\\n")');
    assert.match(rendered, /RG620UA-EU/);
    assert.match(rendered, /ns-port-item-portless/);
    assert.match(rendered, /cdc_ncm/);
  } finally {
    probe.cleanup();
  }
});

test('the new-session picker groups ownership, orders AT before DIAG, and never duplicates a port', () => {
  const probe = boot();
  try {
    probe.sandbox.__ports = [
      {
        device: 'COM8', tree_group: 'EC200A-CNAA @ USB 1-2', role: 'at', roleLabel: 'AT',
        roleConfidence: 'high', displayName: 'Quectel AT Port', usb: { usb_path: '1-2', vid_pid: '2c7c:6005' },
      },
      {
        device: 'COM7', tree_group: 'EC200A-CNAA @ USB 1-2', role: 'diag', roleLabel: 'DIAG',
        roleConfidence: 'high', displayName: 'Quectel DIAG Port', usb: { usb_path: '1-2', vid_pid: '2c7c:6005' },
      },
      {
        device: 'COM9', tree_group: 'RG255AA-CN @ USB 1-3', role: 'serial', roleLabel: 'SERIAL',
        roleConfidence: 'high', displayName: 'Quectel Serial Port', usb: { usb_path: '1-3', vid_pid: '2c7c:600c' },
      },
    ];
    probe.read(`
      nsModal.portList = { innerHTML: '', children: [], appendChild(c) { this.children.push(c); } };
      nsModal.portLegend = { innerHTML: '', hidden: true, classList: { toggle(name, value) { this.hidden = value; } } };
      nsModal.ports = __ports;
      nsModal.groups = [
        { name: 'EC200A-CNAA @ USB 1-2', ports: [__ports[0], __ports[1]] },
        { name: 'EC200A-CNAA @ USB 1-2', ports: [__ports[0]] },
        { name: 'Other Serial Ports', ports: [__ports[0]] }
      ];
      nsModal.devicesWithoutPorts = [];
      nsModal.selectedPort = 'COM8';
    `);
    probe.read(`(() => {
      const original = document.createElement;
      document.createElement = () => ({ className: '', innerHTML: '', setAttribute() {}, addEventListener() {} });
      try { renderModalPorts(); } finally { document.createElement = original; }
    })()`);

    const legend = probe.read('nsModal.portLegend.innerHTML');
    assert.match(legend, /ns-port-legend-item[^>]*title="AT command port"[^>]*>[^<]*<span class="usb-ico is-at"/);
    assert.match(legend, /ns-port-legend-item[^>]*title="Diagnostic port \(DM\)"[^>]*>[^<]*<span class="usb-ico is-diag"/);
    assert.doesNotMatch(legend, />AT command port<\/span>|>Diagnostic port \(DM\)<\/span>/,
      'role names live in the hover tooltip instead of taking visible space');

    const rendered = probe.read('nsModal.portList.children.map((c) => c.className + " " + c.innerHTML).join("\\n")');
    assert.match(rendered, /ns-port-group-head[^]*usb-ico is-module[^]*EC200A-CNAA @ USB 1-2[^]*2/);
    // AT comes first inside the module, and the duplicated group entries do not repeat COM8.
    assert.ok(rendered.indexOf('COM8') < rendered.indexOf('COM7'));
    assert.equal(rendered.match(/COM8/g).length, 1);
    assert.equal(rendered.match(/>EC200A-CNAA @ USB 1-2</g).length, 1);
    assert.match(rendered, /ns-port-item ns-port-role-at is-selected[^]*usb-ico is-at[^]*AT command port/);
    assert.match(rendered, /ns-port-item ns-port-role-diag[^]*usb-ico is-diag[^]*Diagnostic port \(DM\)/);
    // A port omitted from the backend group list still rejoins the module named by tree_group.
    assert.match(rendered, /RG255AA-CN @ USB 1-3/);
    assert.match(rendered, /COM9/);
    assert.match(rendered, /AT command port ×1 · Diagnostic port \(DM\) ×1 · USB 1-2 · 2c7c:6005/);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('the new-session picker renders generic USB serial functions as debug ports', () => {
  const probe = boot();
  try {
    probe.sandbox.__ports = [
      {
        device: 'COM41', tree_group: 'Module A @ USB 2-1', role: 'debug', roleLabel: 'DEBUG',
        roleConfidence: 'medium', roleBasis: ['Windows 设备友好名="USB Serial"'],
        displayName: 'USB Serial', usb: { usb_path: '2-1', vid_pid: '2c7c:6005' },
      },
      {
        device: 'COM42', tree_group: 'Module B @ USB 2-2', role: 'debug', roleLabel: 'DEBUG',
        roleConfidence: 'medium', roleBasis: ['Windows 设备友好名="USB Single Serial"'],
        displayName: 'USB Single Serial', usb: { usb_path: '2-2', vid_pid: '2c7c:600c' },
      },
    ];
    probe.read(`
      nsModal.portList = { innerHTML: '', children: [], appendChild(c) { this.children.push(c); } };
      nsModal.portLegend = { innerHTML: '', hidden: true, classList: { toggle(name, value) { this.hidden = value; } } };
      nsModal.ports = __ports;
      nsModal.groups = [{ name: 'Module A @ USB 2-1', ports: [__ports[0]] }, { name: 'Module B @ USB 2-2', ports: [__ports[1]] }];
      nsModal.devicesWithoutPorts = [];
      nsModal.selectedPort = '';
    `);
    probe.read(`(() => {
      const original = document.createElement;
      document.createElement = () => ({ className: '', innerHTML: '', setAttribute() {}, addEventListener() {} });
      try { renderModalPorts(); } finally { document.createElement = original; }
    })()`);

    const rendered = probe.read('nsModal.portList.children.map((c) => c.className + " " + c.innerHTML).join("\\n")');
    assert.match(rendered, /COM41/);
    assert.match(rendered, /COM42/);
    assert.match(rendered, /ns-port-item ns-port-role-debug/);
    assert.match(rendered, /ns-port-badge-debug[^]*Debug serial port/);
    assert.doesNotMatch(rendered, /ns-port-role-at|ns-port-badge-at/);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('a hot-plug rescans the port list only when the usb signature moves', async () => {
  const probe = bootRenderer();
  try {
    // Boot starts the watcher with its own first poll; let that settle before
    // the fakes go in, so it cannot consume them.
    await new Promise((resolve) => setTimeout(resolve, 300));
    const signatures = ['a', 'a', 'b'];
    let rescans = 0;
    probe.sandbox.setTimeout = (fn) => { fn(); return 0; };
    probe.sandbox.requestJson = async (url) => (url === '/api/usb/signature'
      ? { supported: true, signature: signatures.shift() }
      : {});
    probe.sandbox.refreshPorts = async () => { rescans += 1; };
    probe.read('usbHotplugBusy = false; usbHotplugSignatureSeen = null');

    await probe.call('pollUsbHotplug');
    await probe.call('pollUsbHotplug');
    assert.equal(rescans, 0, 'the first answer is the baseline, an unchanged one is ignored');
    await probe.call('pollUsbHotplug');
    assert.equal(rescans, 1);
  } finally {
    probe.cleanup();
  }
});

test('the home port count follows serial ports added and removed while visible', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 300));
    let listed = [{ device: 'COM1', displayName: 'COM1' }];
    probe.sandbox.fetchPortPayload = async () => ({ ports: listed });
    probe.read(`
      els.homePortsStatus = { textContent: '' };
      els.homePortsDot = { classList: { on: false, toggle(name, value) { this.on = value; } } };
      state.activeTab = 'home';
      homePortsPresenceSeen = null;
      homePortsPollBusy = false;
    `);

    await probe.call('pollHomePorts');
    assert.equal(probe.read('els.homePortsStatus.textContent'), '1 port detected');
    assert.equal(probe.read('els.homePortsDot.classList.on'), true);

    listed = [
      { device: 'COM1', displayName: 'COM1' },
      { device: 'COM7', displayName: 'COM7' },
    ];
    await probe.call('pollHomePorts');
    assert.equal(probe.read('els.homePortsStatus.textContent'), '2 ports detected');

    listed = [];
    await probe.call('pollHomePorts');
    assert.equal(probe.read('els.homePortsStatus.textContent'), '0 ports detected');
    assert.equal(probe.read('els.homePortsDot.classList.on'), false);
  } finally {
    probe.cleanup();
  }
});

test('the topology lifts hub ports onto the hub, merges a port into its device, and tags interfaces by role', () => {
  const probe = boot();
  try {
    probe.sandbox.__hosts = [{
      id: 'host:usb3', kind: 'host', label: 'usb3', children: [{
        id: 'usb3', kind: 'hub', label: 'root hub', children: [{
          id: '3-0:1.0', kind: 'interface', label: '接口 0', roles: [{ kind: 'hub' }], children: [
            { id: 'usb3-port1', kind: 'port', label: '端口 1', port_number: 1, children: [] },
            { id: 'usb3-port2', kind: 'port', label: '端口 2', port_number: 2, children: [{
              id: '3-2', kind: 'device', label: 'EC200A', children: [
                { id: '3-2:1.0', kind: 'interface', label: 'If0', net: ['enx1'], roles: [{ kind: 'data', label: '数据通道', confidence: 'high' }] },
                { id: '3-2:1.3', kind: 'interface', label: 'If3', tty: ['ttyUSB1'], roles: [{ kind: 'at', label: 'AT 命令口', confidence: 'high' }] },
                { id: '3-2:1.4', kind: 'interface', label: 'If4', tty: ['ttyUSB2'], roles: [{ kind: 'modem', label: '拨号口', confidence: 'high' }] },
              ],
            }] },
          ],
        }],
      }],
    }];
    probe.read('els.usbTreeLegend = { innerHTML: "", classList: { toggle() {} } }');
    probe.read('state.usbTreeView = "topology"; state.usbTreeFilterText = ""');
    probe.read('state.usbTree = { hosts: __hosts }; state.usbTreeExpanded = new Set(["host:usb3", "usb3", "3-2"])');
    probe.read('renderUsbTree()');
    const html = probe.read('els.usbTreeList.innerHTML');

    // The hub's interface and the occupied port are not rows of their own; the
    // device row carries the port number instead, and the empty port is hidden.
    assert.doesNotMatch(html, /data-usb-node="3-0:1.0"/);
    assert.doesNotMatch(html, /data-usb-node="usb3-port2"/);
    assert.doesNotMatch(html, /data-usb-node="usb3-port1"/);
    assert.match(html, /usb-port-chip[^>]*>P2</);
    assert.match(html, /data-usb-node="3-2"[^]*usb-ico is-module/);
    assert.match(html, /data-usb-node="3-2:1.0"[^]*usb-ico is-net[^]*enx1/);
    assert.match(html, /data-usb-node="3-2:1.3"[^]*usb-ico is-at[^]*data-usb-open="ttyUSB1"/);
    assert.match(html, /data-usb-node="3-2:1.4"[^]*usb-ico is-modem/);
    assert.match(probe.read('els.usbTreeLegend.innerHTML'), /AT command[^]*Modem[^]*Network/);

    probe.read('state.usbTreeShowEmptyPorts = true; renderUsbTree()');
    assert.match(probe.read('els.usbTreeList.innerHTML'), /data-usb-node="usb3-port1"[^>]*is-dim|is-dim[^>]*data-usb-node="usb3-port1"/);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('the topology uses usbtree.exe lane/path prefixes and keeps empty ports', () => {
  const probe = boot();
  try {
    probe.sandbox.__hosts = [{
      id: 'host', kind: 'host', label: 'Intel USB controller', children: [{
        id: 'root', kind: 'hub', label: 'USB Root Hub (USB 3.0)', usb_path: 'usb1', speed: '480', children: [{
          id: 'root-port1', kind: 'port', label: '端口 1', port_number: 1,
          usb_path: '1-1', speed: '480', state: 'connected', children: [{
            id: 'device1', kind: 'device', label: 'USB-Enhanced-SERIAL CH9102', usb_path: '1-1',
            speed: '480', children: [],
          }],
        }, {
          id: 'root-port2', kind: 'port', label: '端口 2', port_number: 2,
          usb_path: '1-2', speed: '5000', state: 'empty', children: [],
        }],
      }],
    }];
    probe.read('els.usbTreeLegend = { innerHTML: "", classList: { toggle() {} } }');
    probe.read('state.usbTreeView = "topology"; state.usbTreeFilterText = ""; state.usbTreeShowEmptyPorts = true');
    probe.read('state.usbTree = { hosts: __hosts }; state.usbTreeExpanded = new Set(["host", "root"])');
    probe.read('renderUsbTree()');
    const html = probe.read('els.usbTreeList.innerHTML');
    assert.match(html, /usb-port-chip is-path[^>]*>HS-\[1-1\][^]*USB-Enhanced-SERIAL CH9102/);
    assert.match(html, /usb-port-chip is-path[^>]*>SS-\[1-2\]/);
    assert.doesNotMatch(html, /data-usb-node="root-port1"/, 'the occupied port merges into its device row');
    assert.match(html, /data-usb-node="root-port2"/, 'the empty physical port remains visible');

    const text = probe.call('usbTreeAsText');
    assert.match(text, /\\---Intel USB controller/);
    assert.match(text, /\\---USB Root Hub \(USB 3\.0\)/);
    assert.match(text, /\|---HS-\[1-1\]: USB-Enhanced-SERIAL CH9102/);
    assert.match(text, /\\---SS-\[1-2\]/);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('USB tree structural labels and roles follow the interface language', () => {
  const probe = boot();
  try {
    assert.equal(probe.call('usbRoleLabel', 'diag'), 'Diagnostic port (DM)');
    assert.equal(probe.call('modalPortRoleView', { role: 'serial', roleLabel: 'UNKNOWN' }).label, 'Unknown function');
    assert.equal(probe.call('usbUiText', 'No driver'), 'No driver');
    assert.equal(probe.call('usbUiText', '根集线器 USB Root Hub (USB 3.0)'), 'Root hub USB Root Hub (USB 3.0)');

    probe.sandbox.probexI18n.apply('zh');
    assert.equal(probe.call('usbRoleLabel', 'diag'), 'Diagnostic port (DM)');
    assert.equal(probe.call('usbUiText', 'Diagnostic port (DM)'), '诊断口（DM）');
    assert.equal(probe.call('usbUiText', 'Unknown function'), '功能未知');
    assert.equal(probe.call('usbUiText', 'No driver'), '无驱动');
    assert.equal(probe.call('usbUiText', 'Connected without serial ports'), '已连接但没有串口');
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('USB detail roles and evidence are English in the English interface', () => {
  const probe = boot();
  try {
    probe.read('state.usbTree = { hosts: [], devices: [], detail_level: "topology", detail_note: "" }');
    probe.read('els.usbTreeDetailBody = { innerHTML: "" }');
    probe.read(`renderUsbNodeDetail({
      id: 'if-at', kind: 'interface', label: 'Quectel USB AT Port', tty: ['COM176'],
      roles: [{
        kind: 'at', label: 'AT 命令口', confidence: 'medium',
        basis: [
          '接口号 2',
          'Windows 设备友好名="Quectel USB AT Port"（由驱动或操作系统命名）',
          '接口类别 FF/00/00（厂商自定义，未声明功能）',
          '驱动 option（厂商自定义串口驱动：确认是串口，但驱动未声明其功能）'
        ],
        note: '没有任何一方声明该接口的功能；以上为全部已观测到的证据。'
      }]
    })`);
    const html = probe.read('els.usbTreeDetailBody.innerHTML');
    assert.match(html, /AT command port/);
    assert.match(html, /Interface 2/);
    assert.match(html, /Windows friendly name=&quot;Quectel USB AT Port&quot; \(named by the driver or OS\)/);
    assert.match(html, /Interface class FF\/00\/00 \(vendor-specific; function not declared\)/);
    assert.match(html, /Driver option \(vendor serial driver: it is a serial port, but the driver does not declare its function\)/);
    assert.match(html, /Nothing declares this interface function/);
    assert.doesNotMatch(html, /接口类别|驱动 option（/);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('a composite device\'s detail lists its interfaces, and the split width is clamped', () => {
  const probe = boot();
  try {
    probe.read('state.usbTree = { hosts: [], devices: __devices, detail_level: "full" }');
    probe.read('els.usbTreeDetailBody = { innerHTML: "" }');
    probe.read('renderUsbNodeDetail({ id: "3-4.2", kind: "device", label: "RG620UA-EU" })');
    const html = probe.read('els.usbTreeDetailBody.innerHTML');
    assert.match(html, /Interfaces <span class="usb-field-note">1<\/span>/);
    assert.match(html, /data-usb-node="3-4.2:1.0"[^]*If 0[^]*enx5ae7[^]*driver=cdc_ncm/);

    // The list never squeezes the detail pane below its minimum, nor itself below its own.
    assert.equal(probe.read('clampUsbListWidth(900, 1000)'), 740);
    assert.equal(probe.read('clampUsbListWidth(50, 1000)'), 220);
    assert.equal(probe.read('clampUsbListWidth(400.4, 1000)'), 400);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('a Windows USB row opens the exact PnP device properties on double-click', async () => {
  let dblclick = null;
  const list = {
    innerHTML: '',
    setAttribute() {},
    classList: { toggle() {} },
    addEventListener(type, handler) {
      if (type === 'dblclick') dblclick = handler;
    },
  };
  const probe = bootRenderer({
    platform: 'windows',
    elements: { 'usb-tree-list': () => list },
  });
  try {
    const deviceId = 'USB\\VID_2C7C&PID_6005&MI_02\\6&1b2c3d4&0&0002';
    const opened = [];
    probe.sandbox.probexDesktop.openDeviceProperties = async (id) => { opened.push(id); };
    probe.sandbox.__deviceId = deviceId;
    probe.read(`
      state.usbTree = {
        platform: 'windows',
        hosts: [{ id: __deviceId, kind: 'device', label: 'Quectel USB AT Port', children: [] }],
        devices: [{ id: __deviceId, label: 'Quectel USB AT Port', status: 'serial', interfaces: [] }],
      };
      state.usbTreeView = 'topology';
      state.usbTreeExpanded = new Set();
      state.usbTreeFilterText = '';
      renderUsbTree();
    `);
    assert.match(list.innerHTML, /Double-click to open Windows device properties/);
    assert.equal(typeof dblclick, 'function');

    const row = { getAttribute: (name) => (name === 'data-usb-node' ? deviceId : null) };
    let prevented = false;
    dblclick({
      target: {
        closest(selector) {
          return selector === '[data-usb-node]' ? row : null;
        },
      },
      preventDefault() { prevented = true; },
    });
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(opened, [deviceId]);
    assert.equal(prevented, true);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});
