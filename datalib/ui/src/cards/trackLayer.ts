// The tracks, drawn by the graphics card inside MapLibre. The points are
// uploaded once with their times; moving the selection changes two numbers,
// so it costs the same however many points there are.
//
// A line is thousands of short pieces lying over each other. Blended one on
// another, their soft edges add up to a hard one, so each pass is drawn to a
// picture of its own where every pixel keeps only the piece nearest it, and
// that picture is laid on the map once.

import type { CustomLayerInterface, Map as MapLibre } from "maplibre-gl";
import { mercX, mercY, type TrackDoc } from "./trackDoc";
import type { Range } from "./trackTime";

const FLOATS = 5;
const NEVER = 1e30;

/// How many colours there are before they repeat.
export const COLOURS = 6;

const VERTEX = `#version 300 es
#define COLOURS ${COLOURS}
precision highp float;
layout(location=0) in vec2 a;
layout(location=1) in vec3 aInfo; // seconds, segment, track
layout(location=2) in vec2 b;
layout(location=3) in vec3 bInfo;
uniform vec2 uCentre;
uniform vec2 uHalf;
uniform float uScale;
uniform float uRadius;
uniform vec2 uTime;
uniform vec3 uColours[COLOURS];
flat out vec2 vA;
flat out vec2 vB;
flat out vec3 vColour;
flat out float vTrack;
out vec2 vAt;
void main() {
  gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
  if (aInfo.y != bInfo.y) return;
  float gap = bInfo.x - aInfo.x;
  float f0 = 0.0;
  float f1 = 1.0;
  if (gap > 0.0) {
    f0 = clamp((uTime.x - aInfo.x) / gap, 0.0, 1.0);
    f1 = clamp((uTime.y - aInfo.x) / gap, 0.0, 1.0);
  }
  if (bInfo.x < uTime.x || aInfo.x > uTime.y) return;
  vec2 pa = (a - uCentre) * uScale;
  vec2 pb = (b - uCentre) * uScale;
  vA = mix(pa, pb, f0);
  vB = mix(pa, pb, f1);
  vec2 d = vB - vA;
  float len = length(d);
  vec2 u = len > 0.0 ? d / len : vec2(1.0, 0.0);
  vec2 n = vec2(-u.y, u.x);
  float r = uRadius + 1.0;
  float along = (gl_VertexID & 1) == 0 ? 0.0 : 1.0;
  float side = gl_VertexID < 2 ? -1.0 : 1.0;
  vAt = mix(vA - u * r, vB + u * r, along) + n * side * r;
  vColour = uColours[int(aInfo.z) % COLOURS];
  vTrack = aInfo.z;
  gl_Position = vec4(vAt.x / uHalf.x, -vAt.y / uHalf.y, 0.0, 1.0);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
flat in vec2 vA;
flat in vec2 vB;
flat in vec3 vColour;
flat in float vTrack;
in vec2 vAt;
uniform float uRadius;
out vec4 colour;
void main() {
  vec2 ab = vB - vA;
  float t = clamp(dot(vAt - vA, ab) / max(dot(ab, ab), 1e-9), 0.0, 1.0);
  float d = distance(vAt, vA + ab * t);
  float alpha = clamp(uRadius + 0.5 - d, 0.0, 1.0);
  if (alpha <= 0.0) discard;
  colour = vec4(vColour * alpha, alpha);
  // A line's body is in front of any edge, a later track's in front of an
  // earlier one's, and of two edges the nearer piece's.
  gl_FragDepth = alpha >= 1.0 ? 0.4 * (1.0 - vTrack / 65536.0) : 0.5 + 0.5 * d / (uRadius + 1.0);
}`;

const LAY_VERTEX = `#version 300 es
out vec2 vUv;
void main() {
  vUv = vec2(gl_VertexID == 1 ? 2.0 : 0.0, gl_VertexID == 2 ? 2.0 : 0.0);
  gl_Position = vec4(vUv * 2.0 - 1.0, 0.0, 1.0);
}`;
const LAY_FRAGMENT = `#version 300 es
precision highp float;
uniform sampler2D uPicture;
in vec2 vUv;
out vec4 colour;
void main() { colour = texture(uPicture, vUv); }`;

function link(gl: WebGL2RenderingContext, vertex: string, fragment: string): WebGLProgram {
  const program = gl.createProgram()!;
  for (const [kind, source] of [
    [gl.VERTEX_SHADER, vertex],
    [gl.FRAGMENT_SHADER, fragment],
  ] as const) {
    const shader = gl.createShader(kind)!;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS))
      throw new Error(gl.getShaderInfoLog(shader) ?? "shader");
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS))
    throw new Error(gl.getProgramInfoLog(program) ?? "link");
  return program;
}

/// A run of line pieces with the box and the time they fill, so a pass skips
/// those off the screen or outside the selection.
type Chunk = { first: number; count: number; box: [number, number, number, number]; time: Range };
type Level = {
  upToZoom: number;
  chunks: Chunk[];
  vao: WebGLVertexArrayObject;
  buffer: WebGLBuffer;
};
const CHUNK = 2048;
export type RGB = [number, number, number];
export type Look = { track: RGB[]; dim: RGB[]; casing: RGB };

/// The zooms a thinned copy is made for; past the last, every point is drawn.
const THINNED = [9, 12, 15, 17, 19];

/// The points a map at `zoom` can tell apart: one is left out while it is
/// within 0.6 pixels of the last one kept.
function thin(doc: TrackDoc, zoom: number | null, origin: [number, number]): Float32Array {
  const apart = zoom === null ? 0 : 0.6 / (512 * 2 ** zoom);
  const out = new Float32Array(doc.count * FLOATS);
  let n = 0;
  let segment = 0;
  doc.tracks.forEach((tr, colour) => {
    if (tr.is === "route") return;
    for (const seg of tr.segments) {
      segment++;
      let [kx, ky] = [Infinity, Infinity];
      let last = NEVER;
      for (let i = seg.from; i < seg.to; i++) {
        const [x, y] = [doc.x[i], doc.y[i]];
        if (!Number.isNaN(doc.t[i])) last = doc.t[i];
        if (i !== seg.to - 1 && Math.hypot(x - kx, y - ky) < apart) continue;
        [kx, ky] = [x, y];
        out[n++] = x - origin[0];
        out[n++] = y - origin[1];
        out[n++] = last;
        out[n++] = segment;
        out[n++] = colour;
      }
    }
  });
  return out.slice(0, n);
}

function chunksOf(data: Float32Array): Chunk[] {
  const pieces = data.length / FLOATS - 1;
  const out: Chunk[] = [];
  for (let first = 0; first < pieces; first += CHUNK) {
    const count = Math.min(CHUNK, pieces - first);
    const box: Chunk["box"] = [Infinity, Infinity, -Infinity, -Infinity];
    const time = { start: Infinity, end: -Infinity };
    for (let p = first; p <= first + count; p++) {
      const [x, y, t] = [data[p * FLOATS], data[p * FLOATS + 1], data[p * FLOATS + 2]];
      box[0] = Math.min(box[0], x);
      box[1] = Math.min(box[1], y);
      box[2] = Math.max(box[2], x);
      box[3] = Math.max(box[3], y);
      time.start = Math.min(time.start, t);
      time.end = Math.max(time.end, t);
    }
    out.push({ first, count, box, time });
  }
  return out;
}

export class TrackLayer implements CustomLayerInterface {
  id = "tracks";
  type = "custom" as const;
  renderingMode = "2d" as const;
  selection: Range | null = null;
  /// Over a street map the quiet tracks need an edge to stand off its roads.
  outlined = false;
  private map!: MapLibre;
  private gl!: WebGL2RenderingContext;
  private program!: WebGLProgram;
  private lay!: WebGLProgram;
  private empty!: WebGLVertexArrayObject;
  private frame!: WebGLFramebuffer;
  private picture!: WebGLTexture;
  private depth!: WebGLRenderbuffer;
  private size: [number, number] = [0, 0];
  private uniforms: Record<string, WebGLUniformLocation | null> = {};
  private levels: Level[] = [];
  private origin: [number, number] = [0, 0];

  constructor(
    private doc: TrackDoc,
    public look: Look,
  ) {}

  onAdd(map: MapLibre, context: WebGLRenderingContext | WebGL2RenderingContext) {
    this.map = map;
    const gl = (this.gl = context as WebGL2RenderingContext);
    const program = (this.program = link(gl, VERTEX, FRAGMENT));
    this.lay = link(gl, LAY_VERTEX, LAY_FRAGMENT);
    this.empty = gl.createVertexArray()!;
    this.frame = gl.createFramebuffer()!;
    this.picture = gl.createTexture()!;
    this.depth = gl.createRenderbuffer()!;
    for (const u of ["uCentre", "uHalf", "uScale", "uRadius", "uTime", "uColours"])
      this.uniforms[u] = gl.getUniformLocation(program, u);
    this.setDoc(this.doc);
  }

  setDoc(doc: TrackDoc) {
    this.doc = doc;
    const gl = this.gl;
    this.free();
    // Positions are 32-bit floats, so they are kept from the middle of the
    // data: near it they are good to a millimetre.
    let [lo, hi, top, bottom] = [Infinity, -Infinity, Infinity, -Infinity];
    for (let i = 0; i < doc.count; i++) {
      lo = Math.min(lo, doc.x[i]);
      hi = Math.max(hi, doc.x[i]);
      top = Math.min(top, doc.y[i]);
      bottom = Math.max(bottom, doc.y[i]);
    }
    this.origin = doc.count ? [(lo + hi) / 2, (top + bottom) / 2] : [0, 0];
    for (const zoom of [...THINNED, null]) {
      const data = thin(doc, zoom, this.origin);
      const vao = gl.createVertexArray()!;
      const buffer = gl.createBuffer()!;
      gl.bindVertexArray(vao);
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
      gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
      for (let where = 0; where < 4; where++) {
        gl.enableVertexAttribArray(where);
        gl.vertexAttribDivisor(where, 1);
      }
      gl.bindVertexArray(null);
      this.levels.push({ upToZoom: zoom ?? Infinity, chunks: chunksOf(data), vao, buffer });
    }
    this.map.triggerRepaint();
  }

  private free() {
    for (const l of this.levels) {
      this.gl.deleteBuffer(l.buffer);
      this.gl.deleteVertexArray(l.vao);
    }
    this.levels = [];
  }

  onRemove() {
    this.free();
    this.gl.deleteProgram(this.program);
    this.gl.deleteProgram(this.lay);
    this.gl.deleteVertexArray(this.empty);
    this.gl.deleteFramebuffer(this.frame);
    this.gl.deleteTexture(this.picture);
    this.gl.deleteRenderbuffer(this.depth);
  }

  /// The picture a pass is drawn to, the map's size, or twice it on a screen
  /// whose pixels are large enough to see.
  private resize(width: number, height: number) {
    if (this.size[0] === width && this.size[1] === height) return;
    this.size = [width, height];
    const gl = this.gl;
    gl.bindTexture(gl.TEXTURE_2D, this.picture);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    for (const [k, v] of [
      [gl.TEXTURE_MIN_FILTER, gl.LINEAR],
      [gl.TEXTURE_MAG_FILTER, gl.LINEAR],
      [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE],
      [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
    ])
      gl.texParameteri(gl.TEXTURE_2D, k, v);
    gl.bindRenderbuffer(gl.RENDERBUFFER, this.depth);
    gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, width, height);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this.picture, 0);
    gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, this.depth);
  }

  render() {
    const { gl, map, uniforms: u } = this;
    const zoom = map.getZoom();
    const level = this.levels.find((l) => zoom <= l.upToZoom);
    if (!level?.chunks.length) return;
    const canvas = map.getCanvas();
    const mapRatio = canvas.width / canvas.clientWidth;
    const finer = mapRatio < 2 ? 2 : 1;
    const ratio = mapRatio * finer;
    const [width, height] = [canvas.width * finer, canvas.height * finer];
    const target = gl.getParameter(gl.FRAMEBUFFER_BINDING) as WebGLFramebuffer | null;
    const scale = 512 * 2 ** zoom * ratio;
    const centre = map.getCenter();
    const [cx, cy] = [mercX(centre.lng) - this.origin[0], mercY(centre.lat) - this.origin[1]];
    const reach = [width / 2 + 24, height / 2 + 24].map((v) => v / scale);
    const inView = level.chunks.filter(
      ({ box }) =>
        box[2] >= cx - reach[0] &&
        box[0] <= cx + reach[0] &&
        box[3] >= cy - reach[1] &&
        box[1] <= cy + reach[1],
    );
    gl.activeTexture(gl.TEXTURE0);
    gl.disable(gl.STENCIL_TEST);
    gl.disable(gl.SCISSOR_TEST);
    gl.disable(gl.CULL_FACE);
    gl.colorMask(true, true, true, true);
    gl.clearColor(0, 0, 0, 0);
    gl.clearDepth(1);
    gl.depthRange(0, 1);
    gl.depthFunc(gl.LEQUAL);
    gl.blendEquation(gl.FUNC_ADD);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    const pass = (colours: RGB[], wide: number, time: Range | null) => {
      gl.bindFramebuffer(gl.FRAMEBUFFER, this.frame);
      this.resize(width, height);
      gl.viewport(0, 0, width, height);
      gl.depthMask(true);
      gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      gl.enable(gl.DEPTH_TEST);
      gl.disable(gl.BLEND);
      gl.useProgram(this.program);
      gl.bindVertexArray(level.vao);
      gl.bindBuffer(gl.ARRAY_BUFFER, level.buffer);
      gl.uniform2f(u.uCentre, cx, cy);
      gl.uniform2f(u.uHalf, width / 2, height / 2);
      gl.uniform1f(u.uScale, scale);
      gl.uniform3fv(u.uColours, colours.flat());
      gl.uniform1f(u.uRadius, (wide / 2) * ratio);
      gl.uniform2f(u.uTime, time?.start ?? -2 * NEVER, time?.end ?? 2 * NEVER);
      for (const c of inView) {
        if (time && (c.time.end < time.start || c.time.start > time.end)) continue;
        // WebGL 2 has no first-instance argument, so the start is moved.
        const stride = FLOATS * 4;
        const from = c.first * stride;
        gl.vertexAttribPointer(0, 2, gl.FLOAT, false, stride, from);
        gl.vertexAttribPointer(1, 3, gl.FLOAT, false, stride, from + 8);
        gl.vertexAttribPointer(2, 2, gl.FLOAT, false, stride, from + stride);
        gl.vertexAttribPointer(3, 3, gl.FLOAT, false, stride, from + stride + 8);
        gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, c.count);
      }
      gl.bindFramebuffer(gl.FRAMEBUFFER, target);
      gl.viewport(0, 0, canvas.width, canvas.height);
      gl.depthMask(false);
      gl.disable(gl.DEPTH_TEST);
      gl.enable(gl.BLEND);
      gl.useProgram(this.lay);
      gl.bindVertexArray(this.empty);
      gl.bindTexture(gl.TEXTURE_2D, this.picture);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    };
    const casing = Array(COLOURS).fill(this.look.casing) as RGB[];
    if (this.outlined) pass(casing, 5, null);
    pass(this.look.dim, this.outlined ? 2.5 : 2, null);
    if (this.selection) {
      pass(casing, 8, this.selection);
      pass(this.look.track, 4.5, this.selection);
    }
    gl.bindVertexArray(null);
  }
}
