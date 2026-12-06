const screenshot = document.querySelector('#preview-image');
const screenshotLink = document.querySelector('#preview-image-link');
const expand = document.querySelector('#expand-preview');
const dialog = document.querySelector('#preview-dialog');
const views = document.querySelectorAll('[data-view]');

views.forEach((link) => {
  link.addEventListener('click', (event) => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    screenshot.src = screenshotLink.href = expand.href = link.href;
    const captions = {
      mixer: 'The Mico workspace with microphone, outputs, plugin sections, emoji sound pads and Now Playing',
      picker: 'Mico’s independent plugin picker showing reviewed and installed plugins',
      routing: 'Mico’s routing canvas connects microphone and soundboard to plugins, mixes and outputs',
    };
    screenshot.alt = captions[link.dataset.view];
    for (const view of views) {
      if (view === link) view.setAttribute('aria-current', 'true');
      else view.removeAttribute('aria-current');
    }
  });
});
for (const link of [screenshotLink, expand]) {
  link.addEventListener('click', (event) => {
    if (!dialog.showModal || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    const image = dialog.querySelector('img');
    image.src = screenshot.src;
    image.alt = screenshot.alt;
    dialog.showModal();
  });
}
dialog.querySelector('button').addEventListener('click', () => dialog.close());
dialog.addEventListener('click', (event) => {
  if (event.target === dialog) dialog.close();
});

const audio = new Audio();
audio.volume = 0.55;
let currentPad;
const status = document.querySelector('#pad-status');
function resetPad(message) {
  currentPad?.classList.remove('is-playing');
  currentPad = undefined;
  status.textContent = message;
}
audio.addEventListener('ended', () => resetPad('Ready to play'));
document.querySelectorAll('[data-sound]').forEach((pad) => {
  pad.addEventListener('click', async (event) => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    currentPad?.classList.remove('is-playing');
    currentPad = pad;
    audio.src = pad.href;
    pad.classList.add('is-playing');
    status.textContent = 'Playing ' + pad.textContent.trim();
    try { await audio.play(); }
    catch (error) {
      if (error.name !== 'AbortError' && currentPad === pad) resetPad('Audio unavailable');
    }
  });
});

if (navigator.clipboard?.writeText) {
  const copyStatus = document.querySelector('#copy-status');
  document.querySelectorAll('[data-copy]').forEach((button) => {
    button.hidden = false;
    button.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(button.dataset.copy);
        copyStatus.textContent = 'Copied ' + button.dataset.copy;
        const label = button.getAttribute('aria-label');
        button.title = 'Copied';
        button.setAttribute('aria-label', 'Copied command');
        setTimeout(() => {
          button.title = 'Copy command';
          button.setAttribute('aria-label', label);
        }, 1400);
      } catch {
        copyStatus.textContent = 'Select the command to copy it manually.';
      }
    });
  });
}
