import { LitElement, html, svg, nothing } from "lit";
import { repeat } from 'lit/directives/repeat.js';
import { live } from 'lit/directives/live.js';
import { Task } from '@lit/task';
import { timeAgo } from './timeago.js';
import { ICONS } from './icons.js';

const LAN_HELP_URL = 'https://github.com/fleshinachair/govee2mqtt-revived/blob/main/docs/LAN.md';

// The colour of white light at a temperature, as an approximation good enough
// for a tile
function kelvin_to_rgb(kelvin) {
  const t = Math.min(Math.max(kelvin, 1000), 40000) / 100;
  const clamp = (v) => Math.round(Math.min(Math.max(v, 0), 255));
  const r = t <= 66 ? 255 : 329.698727446 * Math.pow(t - 60, -0.1332047592);
  const g = t <= 66
    ? 99.4708025861 * Math.log(t) - 161.1195681661
    : 288.1221695283 * Math.pow(t - 60, -0.0755148492);
  const b = t >= 66 ? 255 : t <= 19 ? 0 : 138.5177312231 * Math.log(t - 10) - 305.0447927307;
  return [clamp(r), clamp(g), clamp(b)];
}

const to_hex = (rgb) => `#${rgb.map((v) => v.toString(16).padStart(2, '0')).join('')}`;

// Icons for devices whose model has none of its own
const TYPE_ICONS = {
  'devices.types.light': 'mdi:lightbulb',
  'devices.types.air_purifier': 'mdi:air-purifier',
  'devices.types.thermometer': 'mdi:thermometer',
  'devices.types.socket': 'mdi:power-socket-uk',
  'devices.types.sensor': 'mdi:motion-sensor',
  'devices.types.heater': 'mdi:heat-wave',
  'devices.types.humidifier': 'mdi:air-humidifier',
  'devices.types.dehumidifier': 'mdi:water-percent',
  'devices.types.ice_maker': 'mdi:snowflake',
  'devices.types.aroma_diffuser': 'mdi:air-humidifier',
  'devices.types.fan': 'mdi:fan',
  'devices.types.kettle': 'mdi:kettle',
  'devices.types.air_quality_monitor': 'mdi:molecule-co2',
};

// Types that only report, so there is nothing to switch
const NO_POWER = new Set([
  'devices.types.thermometer',
  'devices.types.sensor',
  'devices.types.air_quality_monitor',
]);

// Types without a light whose colour could be chosen
const NO_COLOR = new Set([
  ...NO_POWER,
  'devices.types.socket',
  'devices.types.kettle',
]);

const SOURCES = {
  'LAN API': 'Local network',
  'AWS IoT API': 'Govee cloud (live updates)',
  'PLATFORM API': 'Govee cloud (API key)',
};

// The table needs a wide window. On a phone or a tablet it would have to be
// scrolled sideways, past sliders that move when touched, so there the devices
// are a list instead, and each one opens to show its controls.
const LIST_LAYOUT = window.matchMedia(
  '(max-width: 767.98px), (pointer: coarse) and (max-width: 1199.98px)');

export class DeviceList extends LitElement {
  timer;
  deviceList;

  static properties = {
    id: { type: String },
    label: { type: String },
    value: { type: String },
  };

  // Effect names by device id, asked for once each
  _effects = new Map();
  // Choices made here that the bridge does not report yet
  _held = new Map();
  // Devices that are open in the list
  _open = new Set();
  // Devices whose whole ID was asked for
  _whole_ids = new Set();
  // The latest touch of a slider, see _touch_slider
  _touch = undefined;

  constructor() {
    super();
    this.value = "";
  }

  _deviceListTask = new Task(this, {
    task: async ([], {signal}) => {
      const response = await fetch('../api/devices', {signal});
      if (!response.ok) {
        throw new Error(response.status);
      }
      const devices = await response.json();
      for (const item of devices) {
        this._load_effects(item);
      }
      return devices;
    },
    args: () => []
  });

  render() {
    return this._deviceListTask.render({
      pending: () => {
        if (this.deviceList === undefined) {
          return html`<p>Loading devices...</p>`;
        }
        return this._render_device_list(this.deviceList);
      },
      complete: (devices) => {
        this.deviceList = devices;
        return this._render_device_list(this.deviceList);
      }
    });
  }

  // This causes the element to appear in the normal DOM which gives it
  // access to the imported bootstrap CSS
  // https://stackoverflow.com/a/58462176/149111
  createRenderRoot() {
    return this;
  }

  ensureTimerStarted() {
    if (this.timer === undefined) {
      this.timer = setInterval(() => {
        this._deviceListTask.run();
      }, 5000);
    }
  }

  ensureTimerStopped() {
    clearInterval(this.timer);
    this.timer = undefined;
  }

  disconnectedCallback() {
    super.disconnectedCallback();
    this.ensureTimerStopped();
    LIST_LAYOUT.removeEventListener('change', this._layout_changed);
  }

  connectedCallback() {
    super.connectedCallback();
    this.ensureTimerStarted();
    LIST_LAYOUT.addEventListener('change', this._layout_changed);
  }

  _layout_changed = () => this.requestUpdate();

  async _load_effects(item) {
    if (NO_COLOR.has(item.device_type)) {
      return;
    }
    const known = this._effects.get(item.id) ?? { names: [], tries: 0 };
    // The list can be empty while the bridge is still starting, so ask a few
    // times, but not for ever: it can cost a request to Govee
    if (known.loading || known.names.length > 0 || known.tries >= 3) {
      return;
    }
    this._effects.set(item.id, { ...known, loading: true });
    let names = [];
    try {
      const response = await fetch(`../api/device/${item.id}/effects`);
      if (response.ok) {
        names = await response.json();
      }
    } catch (err) {
      console.log(`unable to list effects for ${item.id}: ${err}`);
    }
    this._effects.set(item.id, { names, tries: known.tries + 1 });
    this.requestUpdate();
  }

  // What a control should show: a fresh choice until the bridge reports it,
  // so that the next refresh does not put the old value back
  _shown(id, kind, reported) {
    const key = `${id} ${kind}`;
    const held = this._held.get(key);
    if (held === undefined) {
      return reported;
    }
    if (held.value === reported || Date.now() > held.until) {
      this._held.delete(key);
      return reported;
    }
    return held.value;
  }

  _hold(id, kind, value, seconds = 8) {
    this._held.set(`${id} ${kind}`, { value, until: Date.now() + seconds * 1000 });
    this.requestUpdate();
  }

  // White and colour end each other, so a choice of one drops the other
  _forget(id, kind) {
    this._held.delete(`${id} ${kind}`);
  }

  // Send a command, and go back to the reported value if it is refused
  async _send(id, kind, path) {
    let ok = false;
    try {
      ok = (await fetch(`../api/device/${id}/${path}`)).ok;
    } catch (err) {
      console.log(`unable to send ${path} to ${id}: ${err}`);
    }
    if (!ok) {
      this._held.delete(`${id} ${kind}`);
      this.requestUpdate();
    }
  }

  _set_power_on(e) {
    this._power(e.target.dataset.id, e.target.checked);
  }

  // The tile beside a name does what the power switch does
  _toggle_power(e) {
    const device_id = e.currentTarget.dataset.id;
    const item = this.deviceList?.find((d) => d.id === device_id);
    this._power(device_id, !this._shown(device_id, 'power', Boolean(item?.state?.on)));
  }

  _power(device_id, on) {
    this._hold(device_id, 'power', on);
    this._send(device_id, 'power', `power/${on ? 'on' : 'off'}`);
  }

  // A slider moves as soon as a finger lands on it, also when that finger is
  // there to scroll the page. The browser tells the two apart a moment later,
  // with a pointercancel once it scrolls. Then the old value comes back, and
  // whatever the slider still says about that touch is not sent to the light.
  _touch_slider(e) {
    const { id, kind } = e.target.dataset;
    this._touch = { held: this._held.get(`${id} ${kind}`), scrolled: false };
  }

  _scroll_past_slider(e) {
    const { id, kind } = e.target.dataset;
    const key = `${id} ${kind}`;
    if (this._touch?.held) {
      this._held.set(key, this._touch.held);
    } else {
      this._held.delete(key);
    }
    this._touch = { scrolled: true };
    this.requestUpdate();
  }

  _use_keys_on_slider() {
    this._touch = undefined;
  }

  // While the slider is being moved, a refresh must leave it alone
  _drag_brightness(e) {
    if (this._touch?.scrolled) {
      return;
    }
    this._hold(e.target.dataset.id, 'brightness', Number(e.target.value), 30);
  }

  _set_brightness(e) {
    if (this._touch?.scrolled) {
      return;
    }
    const device_id = e.target.dataset.id;
    const level = Number(e.target.value);
    this._hold(device_id, 'brightness', level);
    this._send(device_id, 'brightness', `brightness/${level}`);
  }

  _set_effect(e) {
    const device_id = e.target.dataset.id;
    const name = e.target.value;
    this._hold(device_id, 'effect', name);
    // In the query, because Home Assistant's ingress hands a path on unescaped:
    // a name with "#", "?" or "/" in it would arrive cut short
    this._send(device_id, 'effect', `scene?name=${encodeURIComponent(name)}`);
  }

  // White light at a colour temperature: warm on the left, cool on the right
  _drag_white(e) {
    if (this._touch?.scrolled) {
      return;
    }
    this._forget(e.target.dataset.id, 'color');
    this._hold(e.target.dataset.id, 'kelvin', Number(e.target.value), 30);
  }

  _set_white(e) {
    if (this._touch?.scrolled) {
      return;
    }
    const device_id = e.target.dataset.id;
    const kelvin = Number(e.target.value);
    this._hold(device_id, 'kelvin', kelvin);
    this._send(device_id, 'kelvin', `colortemp/${kelvin}`);
  }

  // While a colour is being picked, a refresh must leave it alone
  _drag_color(e) {
    this._forget(e.target.dataset.id, 'kelvin');
    this._hold(e.target.dataset.id, 'color', e.target.value, 300);
  }

  _set_color(e) {
    const device_id = e.target.dataset.id;
    const color = e.target.value;
    this._hold(device_id, 'color', color);
    // Without the "#": ingress drops it and everything after it
    this._send(device_id, 'color', `color/${color.slice(1)}`);
  }

  _render_summary(devices) {
    const count = devices.length;
    const local = devices.filter((item) => item.lan_active && !item.missing).length;
    const mqtt = devices.some((item) => item.mqtt_connected);
    // The cloud is only worth mentioning to people who gave us an API key
    const apiConfigured = devices.some((item) => item.api_configured);
    const api = devices.filter((item) => item.api_available).length;

    return html`
      <p class="device-summary text-body-secondary">
        <span>${count} ${count === 1 ? 'device' : 'devices'}</span>
        <span>${local} on your local network</span>
        ${apiConfigured ? html`<span>${api} listed by your API key</span>` : nothing}
        <span class="device-state ${mqtt ? 'is-good' : 'is-bad'}">${mqtt ? 'MQTT connected' : 'MQTT not connected'}</span>
      </p>`;
  }

  _room_groups(devices) {
    const groups = new Map();
    for (const item of devices) {
      const room = item.room || 'Unassigned';
      if (!groups.has(room)) {
        groups.set(room, []);
      }
      groups.get(room).push(item);
    }
    return [...groups.entries()];
  }

  // The colour of a light, the same in its tile and in its colour control
  _shown_color(item) {
    if (!item.state) {
      return '#000000';
    }
    const { r, g, b } = item.state.color;
    let rgb = [r, g, b];
    const kelvin = this._shown(item.id, 'kelvin', item.state.kelvin);
    if (kelvin > 0) {
      // A colour temperature wins, as it does in Home Assistant: some
      // lights go on reporting the last colour beside it
      rgb = kelvin_to_rgb(kelvin);
    } else if (r + g + b === 0) {
      // Showing a white temperature rather than a colour
      rgb = [255, 214, 170];
    }
    return this._shown(item.id, 'color', to_hex(rgb));
  }

  // A tile says whether the device is on: filled when it is, in the light's
  // current colour where there is one, and only an outline when it is off
  _render_icon(item) {
    const unreachable = item.controllable === false;
    // Nothing describes most Bluetooth-only devices, and those count as lights
    const by_type = unreachable && item.device_type === 'devices.types.light'
      ? 'mdi:bluetooth'
      : TYPE_ICONS[item.device_type];
    const path = ICONS[item.icon] ?? ICONS[by_type] ?? ICONS['mdi:lightbulb'];
    const picture = html`<svg viewBox="0 0 24 24" aria-hidden="true">${svg`<path fill="currentColor" d=${path}></path>`}</svg>`;

    // Nothing to switch on a sensor, or on a device this bridge cannot reach
    if (unreachable || NO_POWER.has(item.device_type)) {
      return html`<span class="device-icon">${picture}</span>`;
    }

    const state = item.state;
    // A switch just flipped shows at once, as the power switch does
    const reported = Boolean(state?.on);
    const power = this._shown(item.id, 'power', reported);
    const lit = power !== reported ? power : Boolean(state?.light_on ?? state?.on);

    let style = nothing;
    if (state && lit && !NO_COLOR.has(item.device_type)) {
      const color = this._shown_color(item);
      const value = parseInt(color.slice(1), 16);
      const [r, g, b] = [value >> 16, (value >> 8) & 255, value & 255];
      const bright = 0.299 * r + 0.587 * g + 0.114 * b > 150;
      style = `background-color: ${color}; color: ${bright ? '#000' : '#fff'}`;
    }

    return html`
      <button
        type="button"
        class="device-icon ${power ? 'is-on' : ''} ${item.missing && power === reported ? 'is-missing' : ''}"
        style=${style}
        data-id=${item.id}
        title="Switch ${power ? 'off' : 'on'}"
        aria-label="Switch ${item.name} ${power ? 'off' : 'on'}"
        @click=${this._toggle_power}>${picture}</button>`;
  }

  _summarize_state(item) {
    const state = item.state;
    if (item.controllable === false) {
      return 'Bluetooth only: this bridge cannot reach it';
    }
    if (!state) {
      return item.group ? 'Govee reports no status for groups' : 'Waiting for the first reading';
    }
    // Like the tile, this does not wait for the bridge to report a change
    const power = this._shown(item.id, 'power', state.on);
    if (item.group) {
      return `${power ? 'On' : 'Off'} (as last asked: Govee reports no status for groups)`;
    }
    if (NO_POWER.has(item.device_type)) {
      return 'Sensor';
    }
    if (power !== state.on) {
      // The rest is of the time before it was switched
      return power ? 'On' : 'Off';
    }
    // It may have lost its power since. A phone has no room for the tooltip
    // of the status, which says so too
    const seen = item.missing ? 'Last seen: ' : '';
    if (!power) {
      return `${seen}Off`;
    }
    const parts = [`${seen}On`];
    if (item.device_type === 'devices.types.light') {
      parts.push(`${state.brightness}%`);
    }
    if (state.scene) {
      parts.push(state.scene);
    }
    return parts.join(' · ');
  }

  // How the bridge reaches a device, in a word or two, and whether that is
  // good or bad where it is either
  _status(item) {
    if (item.controllable === false) {
      return { label: 'Bluetooth only' };
    }
    if (item.group) {
      return {
        label: 'Group',
        title: 'Govee reports no status for groups, so this shows what was last asked of it',
      };
    }
    if (!item.state) {
      return { label: 'No status yet', level: 'is-bad' };
    }
    const source = `Latest status from: ${SOURCES[item.state.source] ?? item.state.source}`;
    if (item.missing) {
      return {
        label: 'Missing',
        level: 'is-bad',
        title: `Nothing heard from it for a while, so what is shown may be out of date. ${source}`,
      };
    }
    if (item.cloud_online === false) {
      return { label: 'Offline in Govee cloud', level: 'is-bad', title: source };
    }
    return { label: item.lan_active ? 'Local network' : 'Govee cloud', level: 'is-good', title: source };
  }

  // One line of words where there used to be a row of badges
  _render_status(item) {
    const { label, level = '', title } = this._status(item);
    if (item.controllable !== false && !item.group && !item.state) {
      return html`<a class="device-state ${level}" href=${LAN_HELP_URL} target="_blank" rel="noopener">${label}: help</a>`;
    }
    return html`
      <span class="device-state ${level}" title=${title ?? nothing}>${label}</span>
      ${item.state && !item.group && item.api_configured && !item.api_available
        ? html`<div class="small text-body-secondary">Not listed by your API key</div>`
        : nothing}`;
  }

  // The end of an ID is enough to tell devices apart
  _render_id(item) {
    const parts = item.id.split(':');
    if (parts.length <= 2 || this._whole_ids.has(item.id)) {
      return html`<tt>${item.id}</tt>`;
    }
    return html`
      <button
        type="button"
        class="btn btn-link btn-sm device-id"
        title="Show the whole ID"
        aria-label="Show the whole ID of ${item.name}"
        data-id=${item.id}
        @click=${this._show_whole_id}>…${parts.slice(-2).join(':')}</button>`;
  }

  _show_whole_id(e) {
    this._whole_ids.add(e.currentTarget.dataset.id);
    this.requestUpdate();
  }

  _render_effects(item) {
    const names = this._effects.get(item.id)?.names ?? [];
    if (names.length === 0) {
      return nothing;
    }
    // With no effect playing, "None" is what is chosen, where it is offered
    const none = names[0] === 'None';
    const current =
      this._shown(item.id, 'effect', item.state?.scene ?? '') || (none ? 'None' : '');
    // Something set elsewhere, or ruled out by the settings, is still shown
    const options = current && !names.includes(current) ? [current, ...names] : names;

    return html`
      <select
        class="form-select form-select-sm device-effect"
        data-id=${item.id}
        aria-label="Effect for ${item.name}"
        @change=${this._set_effect}>
        ${none ? nothing : html`
          <option value="" disabled .selected=${live(!current)}>Choose…</option>`}
        ${repeat(options, (name) => name, (name) => html`
          <option value=${name} .selected=${live(name === current)}>${name}</option>`)}
      </select>`;
  }

  _render_white(item) {
    const range = item.color_temp_range;
    if (!range || item.controllable === false || NO_COLOR.has(item.device_type)) {
      return nothing;
    }
    const [min, max] = range;
    // 0 while the light shows a colour: the slider then rests in the middle, faded
    const kelvin = this._shown(item.id, 'kelvin', item.state?.kelvin ?? 0);

    return html`
      <input
        class="form-range device-white ${kelvin ? '' : 'is-unused'}"
        type="range"
        min=${min}
        max=${max}
        step="100"
        data-id=${item.id}
        data-kind="kelvin"
        aria-label="White temperature for ${item.name}"
        title=${kelvin ? `${kelvin} K` : 'White light, warm to cool'}
        @pointerdown=${this._touch_slider}
        @pointercancel=${this._scroll_past_slider}
        @keydown=${this._use_keys_on_slider}
        @input=${this._drag_white}
        @change=${this._set_white}
        .value=${live(String(kelvin || Math.round((min + max) / 200) * 100))}>`;
  }

  // The controls of a device, or nothing in place of one that it has no use for
  _controls(item) {
    // Nothing here can reach a Bluetooth-only device
    const unreachable = item.controllable === false;

    const power_switch = unreachable || NO_POWER.has(item.device_type) ? nothing : html`
      <span class="form-switch"><input
        data-id=${item.id}
        class="form-check-input"
        type="checkbox"
        role="switch"
        aria-label="Power for ${item.name}"
        @click=${this._set_power_on}
        .checked=${live(this._shown(item.id, 'power', Boolean(item.state?.on)))}
      ></span>`;

    const color_picker = unreachable || NO_COLOR.has(item.device_type) ? nothing : html`
      <input
        class="form-control form-control-color"
        data-id=${item.id}
        aria-label="Color for ${item.name}"
        @input=${this._drag_color}
        @change=${this._set_color}
        type="color"
        .value=${live(this._shown_color(item))}>`;

    const brightness = unreachable || item.device_type !== 'devices.types.light' ? nothing : html`
      <input
        class="form-range device-brightness"
        type="range"
        min="1"
        max="100"
        data-id=${item.id}
        data-kind="brightness"
        aria-label="Brightness for ${item.name}"
        title="${this._shown(item.id, 'brightness', item.state?.brightness ?? 0)}%"
        ?disabled=${!item.state || item.group}
        @pointerdown=${this._touch_slider}
        @pointercancel=${this._scroll_past_slider}
        @keydown=${this._use_keys_on_slider}
        @input=${this._drag_brightness}
        @change=${this._set_brightness}
        .value=${live(String(this._shown(item.id, 'brightness', item.state?.brightness ?? 0)))}>`;

    const effects = unreachable ? nothing : this._render_effects(item);
    return { power_switch, color_picker, brightness, white: this._render_white(item), effects };
  }

  _render_updated(item) {
    return item.state ? html`${timeAgo(new Date(item.state.updated))}` : nothing;
  }

  _render_row = (item) => {
    const { power_switch, color_picker, brightness, white, effects } = this._controls(item);
    const waiting = !item.state && !item.group && item.controllable !== false;

    return html`
      <tr class="device-row ${waiting ? 'table-warning' : ''}">
        <td>
          <div class="device-name">
            ${this._render_icon(item)}
            <div>
              <div>${item.name}</div>
              <div class="small text-body-secondary">${this._summarize_state(item)}</div>
            </div>
          </div>
        </td>
        <td>${item.ip}</td>
        <td>${item.sku}</td>
        <td>${power_switch}</td>
        <td>${color_picker}</td>
        <td>${white}</td>
        <td>${brightness}</td>
        <td>${effects}</td>
        <td>${this._render_id(item)}</td>
        <td style="width: 10em">${this._render_updated(item)}</td>
        <td>${this._render_status(item)}</td>
      </tr>`;
  }

  _toggle_open(e) {
    const { id } = e.currentTarget.dataset;
    if (!this._open.delete(id)) {
      this._open.add(id);
    }
    this.requestUpdate();
  }

  // One device in the list: the tile switches it, the rest opens it
  _render_entry = (item) => {
    const open = this._open.has(item.id);
    const { label, level } = this._status(item);

    return html`
      <li class="device-entry">
        <div class="device-name">
          ${this._render_icon(item)}
          <button
            type="button"
            class="device-open"
            aria-expanded=${open}
            data-id=${item.id}
            @click=${this._toggle_open}>
            <span>
              <span class="d-block">${item.name}</span>
              <span class="d-block small text-body-secondary">${this._summarize_state(item)}</span>
              ${item.state && level === 'is-bad'
                ? html`<span class="d-block small device-state is-bad">${label}</span>`
                : nothing}
            </span>
          </button>
        </div>
        ${open ? this._render_details(item) : nothing}
      </li>`;
  }

  _render_details(item) {
    const { color_picker, brightness, white, effects } = this._controls(item);
    const level = this._shown(item.id, 'brightness', item.state?.brightness);
    const kelvin = this._shown(item.id, 'kelvin', item.state?.kelvin);
    const control = (name, input) => input === nothing
      ? nothing
      : html`<div><span class="small text-body-secondary">${name}</span>${input}</div>`;
    const fact = (name, value) => value === nothing || value === null
      ? nothing
      : html`<dt>${name}</dt><dd>${value}</dd>`;

    return html`
      <div class="device-details">
        ${control('Effect', effects)}
        ${control(level === undefined ? 'Brightness' : `Brightness (${level}%)`, brightness)}
        ${control(kelvin ? `White (${kelvin} K)` : 'White', white)}
        ${control('Color', color_picker)}
        <dl>
          ${fact('Status', this._render_status(item))}
          ${fact('Last updated', this._render_updated(item))}
          ${fact('Model', item.sku)}
          ${fact('IP', item.ip)}
          ${fact('ID', this._render_id(item))}
        </dl>
      </div>`;
  }

  _render_table(items) {
    return html`
      <div class="table-responsive">
        <table class="table table-sm align-middle">
          <thead>
            <tr>
              <th scope="col">Name</th>
              <th scope="col">IP</th>
              <th scope="col">SKU</th>
              <th scope="col">Power</th>
              <th scope="col">Color</th>
              <th scope="col">White</th>
              <th scope="col">Brightness</th>
              <th scope="col">Effect</th>
              <th scope="col">ID</th>
              <th scope="col">Last Updated</th>
              <th scope="col">Status</th>
            </tr>
          </thead>
          <tbody>
            ${repeat(items, (item) => item.id, this._render_row)}
          </tbody>
        </table>
      </div>`;
  }

  _render_device_list = (devices) => {
    const groups = this._room_groups(devices);
    // Without rooms there is nothing to tell apart, so no heading
    const headings = groups.length > 1 || groups.some(([room]) => room !== 'Unassigned');

    return html`
      ${this._render_summary(devices)}
      ${repeat(groups, ([room]) => room, ([room, items]) => html`
        <section class="device-room-section mb-4">
          ${headings ? html`<h2>${room}</h2>` : nothing}
          ${LIST_LAYOUT.matches
            ? html`<ul class="device-entries">${repeat(items, (item) => item.id, this._render_entry)}</ul>`
            : this._render_table(items)}
        </section>
      `)}`;
  }
}

customElements.define("gv-device-list", DeviceList);
