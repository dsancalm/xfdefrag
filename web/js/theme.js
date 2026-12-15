// SPDX-License-Identifier: MIT
// Runs in <head> before the page is painted: applies the saved theme, or the
// system one, as the "dark" class on <html> (the same class the app's tokens use).
(function () {
  var saved = null;
  try { saved = localStorage.getItem('xfdefrag-tema'); } catch (e) { /* storage blocked */ }
  var dark = saved ? saved === 'oscuro' : matchMedia('(prefers-color-scheme: dark)').matches;
  document.documentElement.classList.toggle('dark', dark);
  document.documentElement.classList.add('js');
})();
