(function website() {
  loadMenu();
  loadLatestRelease();
  loadCatalogue();
  loadDocs();
  loadImageModal();

  function loadMenu() {
    var header = document.querySelector('.amafu-nav');
    var toggle = document.querySelector('.amafu-nav__toggle');
    if (!header || !toggle) {
      return;
    }
    toggle.addEventListener('click', function () {
      var isOpen = header.classList.toggle('is-menu-open');
      toggle.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
      toggle.textContent = isOpen ? 'Close' : 'Menu';
    });
  }

  function loadLatestRelease() {
    var line = document.getElementById('latest-release');
    if (!line) {
      return;
    }
    fetch('/api/releases?track=stable&limit=1')
      .then(function (response) { return response.json(); })
      .then(function (payload) {
        var latest = (payload.items || [])[0];
        if (!latest || !latest.downloads.installer) {
          return;
        }
        var megabytes = Math.round((latest.installerSize || 0) / 1000000);
        line.innerHTML = 'Release <strong>' + escapeHtml(latest.version) + '</strong>, published ' +
          escapeHtml(latest.publishedAt.slice(0, 10)) + (megabytes ? ', ' + megabytes + ' MB' : '') + '. <a href="/images">All releases</a>';
      })
      .catch(function () {});
  }

  function loadCatalogue() {
    var rows = document.getElementById('release-rows');
    if (!rows) {
      return;
    }

    var track = document.getElementById('track');
    var arch = document.getElementById('arch');
    var search = document.getElementById('search');

    function buildQuery() {
      var params = new URLSearchParams();
      if (track && track.value) {
        params.set('track', track.value);
      }
      if (arch && arch.value) {
        params.set('arch', arch.value);
      }
      if (search && search.value) {
        params.set('q', search.value);
      }
      params.set('limit', '100');
      return params.toString();
    }

    function row(item) {
      var shortHash = item.imageSha256;
      if (/^[a-f0-9]{64}$/i.test(item.imageSha256)) {
        shortHash = item.imageSha256.slice(0, 6) + '…' + item.imageSha256.slice(-6);
      }
      var release = document.createElement('tr');
      release.innerHTML = '<td data-heading="Release"><strong>' + escapeHtml(item.version) + '</strong></td>' +
        '<td data-heading="Architecture">' + escapeHtml(item.arch) + '</td>' +
        '<td data-heading="Track">' + escapeHtml(item.track) + '</td>' +
        '<td data-heading="Installer">' + (item.downloads.installer ? '<a href="' + encodeURI(item.downloads.installer) + '">amafu-' + escapeHtml(item.version) + '-installer.img</a>' : '—') + '</td>' +
        '<td data-heading="Image"><a href="' + encodeURI(item.downloads.image) + '">' + escapeHtml(item.imageFileName) + '</a></td>' +
        '<td data-heading="Manifest"><a href="' + encodeURI(item.downloads.manifest) + '">' + escapeHtml(item.manifestFileName) + '</a></td>' +
        '<td data-heading="SHA256"><a href="' + encodeURI(item.downloads.sha256) + '"><code>' + escapeHtml(shortHash) + '</code></a></td>' +
        '<td data-heading="Published">' + escapeHtml(item.publishedAt.slice(0, 10)) + '</td>';
      return release;
    }

    function draw(items) {
      rows.innerHTML = '';
      for (var index = 0; index < items.length; index += 1) {
        rows.appendChild(row(items[index]));
      }
      if (items.length === 0) {
        var empty = document.createElement('tr');
        empty.innerHTML = '<td colspan="8">No releases match your filters.</td>';
        rows.appendChild(empty);
      }
    }

    function fetchReleases() {
      var endpoint = '/api/releases?' + buildQuery();
      fetch(endpoint)
        .then(function (response) { return response.json(); })
        .then(function (payload) { draw(payload.items || []); });
    }

    fetchReleases();
    if (track) {
      track.addEventListener('change', fetchReleases);
    }
    if (arch) {
      arch.addEventListener('change', fetchReleases);
    }
    if (search) {
      search.addEventListener('input', fetchReleases);
    }
  }

  function loadDocs() {
    var list = document.getElementById('docs-list');
    var content = document.getElementById('docs-content');
    if (!list || !content) {
      return;
    }

    function choose(path) {
      fetch('/api/docs/' + encodeURI(path))
        .then(function (response) {
          if (!response.ok) {
            throw new Error('Document not found');
          }
          return response.json();
        })
        .then(function (page) {
          content.innerHTML = '<h2>' + escapeHtml(page.title) + '</h2>' + page.html;
          if (window.location.hash.slice(1) !== path) {
            history.replaceState(null, '', '#' + path);
          }
          content.scrollTop = 0;
        })
        .catch(function () {
          content.innerHTML = '<p>Unable to load this document.</p>';
        });
    }

    fetch('/api/docs')
      .then(function (response) { return response.json(); })
      .then(function (payload) {
        var items = payload.items || [];
        if (items.length === 0) {
          list.innerHTML = '<p>No docs found.</p>';
          return;
        }
        var groups = {};
        for (var index = 0; index < items.length; index += 1) {
          var item = items[index];
          if (!groups[item.category]) {
            groups[item.category] = [];
          }
          groups[item.category].push(item);
        }
        var order = ['guides', 'reference', 'decisions', 'upstream'];
        var rank = function (category) {
          var position = order.indexOf(category);
          return position === -1 ? order.length : position;
        };
        var categories = Object.keys(groups).sort(function (left, right) {
          return rank(left) - rank(right) || left.localeCompare(right);
        });
        var html = '';
        for (var categoryIndex = 0; categoryIndex < categories.length; categoryIndex += 1) {
          var category = categories[categoryIndex];
          html += '<h5>' + escapeHtml(category) + '</h5><ul class="p-list">';
          var group = groups[category];
          for (var itemIndex = 0; itemIndex < group.length; itemIndex += 1) {
            var current = group[itemIndex];
            html += '<li class="p-list__item"><a href="#" data-doc-path="' + escapeAttribute(current.path) + '">' + escapeHtml(current.title) + '</a></li>';
          }
          html += '</ul>';
        }
        list.innerHTML = html;
        var links = list.querySelectorAll('[data-doc-path]');
        for (var linkIndex = 0; linkIndex < links.length; linkIndex += 1) {
          links[linkIndex].addEventListener('click', function (event) {
            event.preventDefault();
            var path = event.currentTarget.getAttribute('data-doc-path');
            if (path) {
              choose(path);
            }
          });
        }
        var wanted = decodeURIComponent(window.location.hash.slice(1));
        var known = items.some(function (item) { return item.path === wanted; });
        var guides = groups.guides || items;
        choose(known ? wanted : guides[0].path);
        window.addEventListener('hashchange', function () {
          var path = decodeURIComponent(window.location.hash.slice(1));
          if (path) {
            choose(path);
          }
        });
      });
  }

  function loadImageModal() {
    var links = document.querySelectorAll('.amafu-shot-link');
    if (!links.length) {
      return;
    }

    var modal = document.createElement('div');
    modal.className = 'amafu-modal';
    modal.innerHTML = '<div class="amafu-modal__stage"><img class="amafu-modal__image" alt="" /></div>';
    document.body.appendChild(modal);

    var stage = modal.querySelector('.amafu-modal__stage');
    var image = modal.querySelector('.amafu-modal__image');
    var scale = 1;

    function applyScale() {
      image.style.transform = 'scale(' + scale + ')';
    }

    function zoom(step) {
      scale = Math.max(0.5, Math.min(5, scale + step));
      applyScale();
    }

    function open(source, alt) {
      image.src = source;
      image.alt = alt || '';
      scale = 1;
      applyScale();
      modal.classList.add('is-open');
    }

    function close() {
      modal.classList.remove('is-open');
      image.src = '';
      image.alt = '';
    }

    for (var index = 0; index < links.length; index += 1) {
      links[index].addEventListener('click', function (event) {
        event.preventDefault();
        var target = event.currentTarget;
        var preview = target.querySelector('img');
        open(target.getAttribute('href'), preview ? preview.alt : 'Amafu screenshot');
      });
    }

    modal.addEventListener('click', function (event) {
      if (event.target === stage) {
        close();
      }
    });

    stage.addEventListener('wheel', function (event) {
      if (!modal.classList.contains('is-open')) {
        return;
      }
      event.preventDefault();
      zoom(event.deltaY < 0 ? 0.15 : -0.15);
    }, { passive: false });

    window.addEventListener('keydown', function (event) {
      if (!modal.classList.contains('is-open')) {
        return;
      }
      if (event.key === 'Escape') {
        close();
      }
    });
  }

  function escapeHtml(text) {
    return String(text)
      .replaceAll('&', '&amp;')
      .replaceAll('<', '&lt;')
      .replaceAll('>', '&gt;')
      .replaceAll('"', '&quot;')
      .replaceAll("'", '&#39;');
  }

  function escapeAttribute(text) {
    return escapeHtml(text).replaceAll('/', '&#47;');
  }
})();
