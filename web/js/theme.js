// SPDX-License-Identifier: MIT
// Runs in <head> before the page is painted: applies the saved theme, or the
// system one, as the "dark" class on <html> (the same class the app's tokens use).
(function () {
  var saved = null;
  try { saved = localStorage.getItem('xfdefrag-tema'); } catch (e) { /* storage blocked */ }
  var dark = saved ? saved === 'oscuro' : matchMedia('(prefers-color-scheme: dark)').matches;
  var classes = document.documentElement.classList;
  classes.toggle('dark', dark);
  classes.add('js');
  // Paper is white: print in the light theme, and then go back.
  var wasDark;
  addEventListener('beforeprint', function () { wasDark = classes.contains('dark'); classes.remove('dark'); });
  addEventListener('afterprint', function () { classes.toggle('dark', wasDark); });
  // Coming from the other language the page already cross-fades in.
  addEventListener('pagereveal', function (e) { if (e.viewTransition) classes.add('arrived'); });
})();
