'use strict';

const frame = document.querySelector('#demo iframe');
document.getElementById('reset').onclick = () => {
  frame.contentWindow.location.replace(frame.src);
};

const steps = document.querySelectorAll('[data-step]');
const screenshot = document.getElementById('screenshot');
for (const step of steps) {
  step.onclick = () => {
    const scene = step.dataset.step;
    for (const other of steps) other.setAttribute('aria-pressed', other === step);
    for (const text of document.querySelectorAll('[data-caption]')) text.hidden = text.dataset.caption !== scene;
    const path = `media/terminal-${scene}`;
    const image = screenshot.querySelector('img');
    screenshot.href = image.src = `${path}.png`;
    screenshot.querySelector('source').srcset = `${path}-mobile.png`;
    image.alt = `Diskbloom in a native terminal: ${step.textContent}`;
  };
}

const feedback = document.getElementById('feedback');
let copied, timeout;
function clearFeedback() {
  clearTimeout(timeout);
  copied?.setAttribute('href', '#copy');
  feedback.textContent = '';
}

const methods = document.querySelectorAll('[data-method]');
for (const method of methods) {
  method.onclick = () => {
    clearFeedback();
    for (const other of methods) {
      other.setAttribute('aria-pressed', other === method);
      document.getElementById(other.dataset.method).hidden = other !== method;
    }
  };
}

const template = document.getElementById('copy-button');
for (const command of document.querySelectorAll('.command')) {
  const button = template.content.firstElementChild.cloneNode(true);
  command.append(button);
  button.onclick = async () => {
    const code = command.querySelector('code:not([hidden])');
    clearFeedback();
    try {
      await navigator.clipboard.writeText(code.textContent);
      copied = button.querySelector('use');
      copied.setAttribute('href', '#check');
      feedback.textContent = 'Command copied.';
    } catch {
      getSelection().selectAllChildren(code);
      feedback.textContent = 'Command selected. Use your copy shortcut.';
    }
    timeout = setTimeout(clearFeedback, 2200);
  };
}
