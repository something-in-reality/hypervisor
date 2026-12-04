// The rate pages' common part. The title says what the page does, for gputest to wait on:
// `animating` once 60 frames have been drawn since load, `still` once the still picture is laid
// out. `#still` holds the page at one picture; it still repaints one pixel between two colours a
// channel apart for 5 s, so the display keeps receiving frames to snapshot, then rests. `#wheel`
// draws the page once and leaves its scrolling to the wheel, which Firefox scrolls on its
// compositor's thread (APZ); its title is `animating` once the page is drawn.
const still = location.hash == '#still';
const wheel = location.hash == '#wheel';
// No scrollbar: one appears at a scroll and fades at its own pace, across the still's snapshot.
document.documentElement.style.scrollbarWidth = 'none';
// The same words, pages and pictures at every load: a linear congruential generator.
let seed = 1;
function random() { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; }
const WORDS = 'the of and to in is you that it he was for on are as with his they at be this have from or one had by word but not what all were we when your can said there use an each which she do how their if will up other about out many then them these so some her would make like him into time has look two more write go see number no way could people my than first water been call who oil its now find long down day did get come made may part'.split(' ');
function words(n) { let s = []; for (let i = 0; i < n; i++) s.push(WORDS[Math.floor(random() * WORDS.length)]); return s.join(' '); }
// Calls `draw(frame)` every animation frame, or once at `frame` when still.
function animate(draw, frame) {
  if (still) {
    addEventListener('load', async () => {
      await document.fonts.ready;
      draw(frame);
      requestAnimationFrame(() => requestAnimationFrame(() => {
        document.title = 'still';
        const d = document.createElement('div');
        d.style = 'position:fixed;right:0;bottom:0;width:1px;height:1px;background:#808080';
        document.body.appendChild(d);
        const end = performance.now() + 5000;
        (function toggle(t) {
          d.style.background = d.style.background == 'rgb(128, 128, 128)' ? '#818080' : '#808080';
          if (t < end) requestAnimationFrame(toggle);
        })(performance.now());
      }));
    });
    return;
  }
  if (wheel) {
    addEventListener('load', async () => {
      await document.fonts.ready;
      requestAnimationFrame(() => requestAnimationFrame(() => { document.title = 'animating'; }));
    });
    return;
  }
  let n = 0;
  (function tick() { draw(n); n++; if (n == 60) document.title = 'animating'; requestAnimationFrame(tick); })();
}
// Scrolls the page down and back, 12 pixels a frame, from `frame`'s place.
function scroller(frame) {
  const span = document.body.scrollHeight - innerHeight;
  const at = (frame * 12) % (2 * span);
  scrollTo(0, at < span ? at : 2 * span - at);
}
