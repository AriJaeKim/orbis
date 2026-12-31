"""Release profiles, footprint metadata and distribution filenames."""
import json
from pathlib import Path
from runpy import run_path as _run_path

# Load the guard by filename so it cannot come from another checkout.
_sibling_imports = _run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(), 'release_manifest'):
    from . import release_manifest as UU


MANIFEST = 'manifest.json'
ED = UU.ED
TOP = 'fleet-watch'
BINARIES = ('fleet-watch', 'fw-daemon', 'fw-hook-shim', 'fw-mcp') + UU.GOLDEN_BINS[1:]
PROFILE_ORDER = ('headless', 'barebones', 'essential', 'full')
DEFAULT_PROFILE = 'full'

RELEASE_PROFILES = {
    'headless': {
        'id': 'headless',
        'label': 'Headless Server',
        'binaries': ('fleet-watch', 'fw-daemon', 'fw-mcp') + UU.GOLDEN_BINS[1:],
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
        ),
        'addons': (
            'headless service unit (systemd / Task Scheduler / launchd)',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 14.2,
            'exact_core_mb': 14.21,
            'zip_mb': 5.5,
            'addons_total_mb': 0.0,
            'total_with_addons_mb': 14.2,
            'uncompressed': '14.2 MB core archive binaries (8.27 + 2.49 + 3.45 = 14.21 MB; ~5.5 MB zip); no separate add-ons',
            'live_ram': '~38-45 MB live RSS RAM',
            'recommended_min_ram': '128 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
            },
            'addons_mb': {},
            'notes': '',
        },
    },
    'barebones': {
        'id': 'barebones',
        'label': 'Barebones',
        'binaries': BINARIES,
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
            'fw-hook-shim (2.37 MB)',
        ),
        'addons': (
            'Main Console Web UI (3.34 MB)',
            'pacing/burn gates',
            'Auto router & fallback chain',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 16.6,
            'exact_core_mb': 16.58,
            'zip_mb': 6.4,
            'addons_total_mb': 3.34,
            'total_with_addons_mb': 19.9,
            'uncompressed': '16.6 MB core archive binaries (14.21 + 2.37 = 16.58 MB; ~6.4 MB zip); + 3.34 MB Web UI add-on (19.9 MB total)',
            'live_ram': '~40-60 MB daemon RSS RAM',
            'recommended_min_ram': '256 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
                'fw-hook-shim': 2.37,
            },
            'addons_mb': {
                'web-ui': 3.34,
            },
            'notes': '',
        },
    },
    'essential': {
        'id': 'essential',
        'label': 'Pared Down (Essential)',
        'binaries': BINARIES,
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
            'fw-hook-shim (2.37 MB)',
        ),
        'addons': (
            'Main Console Web UI (3.34 MB)',
            'Android APK (0.12 MB)',
            'safety/guard hooks',
            'local SQLite repo RAG index',
            'Coach Loop',
            'starter 24/7 autopilot loops',
            'starter skills',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 16.6,
            'exact_core_mb': 16.58,
            'zip_mb': 6.4,
            'addons_total_mb': 3.46,
            'total_with_addons_mb': 20.0,
            'uncompressed': '16.6 MB core archive binaries (16.58 MB; ~6.4 MB zip); + 3.46 MB add-ons (Web UI 3.34 MB + Android APK 0.12 MB = 20.0 MB total) plus local SQLite repo RAG index',
            'live_ram': '~45-80 MB daemon RSS RAM',
            'recommended_min_ram': '256-512 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
                'fw-hook-shim': 2.37,
            },
            'addons_mb': {
                'web-ui': 3.34,
                'android-apk': 0.12,
            },
            'notes': 'plus local SQLite repo RAG index',
        },
    },
    'full': {
        'id': 'full',
        'label': 'Full',
        'binaries': BINARIES,
        'components': (
            'fw-daemon (8.27 MB)',
            'fleet-watch CLI (2.49 MB)',
            'fw-mcp (3.45 MB)',
            'fw-hook-shim (2.37 MB)',
        ),
        'addons': (
            'Main Console Web UI (3.34 MB)',
            'Android APK (0.12 MB)',
            'Desktop Tauri app (3.45 MB)',
            'Orbis topology',
            '2D customizable grid',
            'Theme Studio',
            'local SQLite repo RAG index',
            'all 24/7 improvement loops',
            'sanitized config/layout/routing/swipe presets (zero secrets or personal paths)',
        ),
        'footprint': {
            'platform': 'windows-x64',
            'version': '0.1.0',
            'uncompressed_mb': 16.6,
            'exact_core_mb': 16.58,
            'zip_mb': 6.4,
            'addons_total_mb': 6.91,
            'total_with_addons_mb': 23.5,
            'uncompressed': '16.6 MB core archive binaries (16.58 MB; ~6.4 MB zip); + 6.91 MB add-ons '
                            '(Web UI 3.34 MB + Android APK 0.12 MB + Desktop Tauri app 3.45 MB = 23.5 MB total) plus local SQLite repo RAG index',
            'live_ram': '~45-80 MB daemon RSS + ~120-220 MB while Desktop WebView2 window is open',
            'recommended_min_ram': '512 MB',
            'binary_sizes_mb': {
                'fw-daemon': 8.27,
                'fleet-watch': 2.49,
                'fw-mcp': 3.45,
                'fw-hook-shim': 2.37,
            },
            'addons_mb': {
                'web-ui': 3.34,
                'android-apk': 0.12,
                'desktop-tauri': 3.45,
            },
            'notes': 'optional local LLMs like Bonsai/Qwen separate',
        },
    },
}


class Stop(Exception):
    pass


def golden_profile(spec, entries=None, zip_bytes=None):
    # Keep the old reference sizes separate from measured per-release sizes.
    fp = spec['footprint']
    spec['components'].extend(UU.GOLDEN_BINS[1:])
    fp['reference_before_golden'] = {key: fp.pop(key) for key in (
        'uncompressed_mb', 'exact_core_mb', 'zip_mb', 'total_with_addons_mb',
        'uncompressed', 'binary_sizes_mb')}
    fp['uncompressed'] = 'See signed release for measured core binary sizes'
    fp['binary_sizes_bytes'] = {b: None for b in spec['binaries']}
    fp['zip_bytes'] = zip_bytes
    if entries is not None:
        for b in spec['binaries']:
            name = b if b in entries else b + '.exe'
            fp['binary_sizes_bytes'][b] = len(entries[name][1])
        fp['uncompressed'] = '%d bytes of core binaries' % sum(fp['binary_sizes_bytes'].values())
    return spec


def get_profile(profile=DEFAULT_PROFILE, entries=None, zip_bytes=None):
    """Return a JSON-serializable manifest copy for one named release profile."""
    spec = RELEASE_PROFILES.get(profile)
    if spec is None:
        raise Stop('unknown release profile %r (expected one of %s)' % (profile, ', '.join(PROFILE_ORDER)))
    fp = dict(spec['footprint'])
    fp['binary_sizes_mb'] = dict(fp['binary_sizes_mb'])
    fp['addons_mb'] = dict(fp['addons_mb'])
    return golden_profile({
        'id': spec['id'],
        'label': spec['label'],
        'binaries': list(spec['binaries']),
        'components': list(spec['components']),
        'addons': list(spec['addons']),
        'footprint': fp,
    }, entries, zip_bytes)


def profiles_manifest():
    """Return the complete manifest describing all four release profiles."""
    return {
        'schema': 1,
        'default': DEFAULT_PROFILE,
        'profiles': {name: get_profile(name) for name in PROFILE_ORDER},
    }


def manifest_filename(profile=DEFAULT_PROFILE):
    get_profile(profile)
    if profile == DEFAULT_PROFILE:
        return MANIFEST
    return f'manifest-{profile}.json'


def archive_filename(version, profile=DEFAULT_PROFILE):
    get_profile(profile)
    if profile == DEFAULT_PROFILE:
        return f'{TOP}-{version}.zip'
    return f'{TOP}-{profile}-{version}.zip'


def patch_filename(prev_version, version, profile=DEFAULT_PROFILE):
    get_profile(profile)
    if profile == DEFAULT_PROFILE:
        return f'patch-{prev_version}-to-{version}.zip'
    return f'patch-{profile}-{prev_version}-to-{version}.zip'


def cmd_profiles(a):
    if a.json:
        payload = get_profile(a.profile) if a.profile else profiles_manifest()
        print(json.dumps(payload, indent=2, sort_keys=True))
        return 0
    names = [a.profile] if a.profile else list(PROFILE_ORDER)
    for name in names:
        spec = get_profile(name)
        fp = spec['footprint']
        print('%s (%s):' % (spec['id'], spec['label']))
        print('  binaries:   %s' % ', '.join(spec['binaries']))
        print('  components: %s' % ' + '.join(spec['components']))
        if spec['addons']:
            print('  add-ons:    %s' % ' + '.join(spec['addons']))
        print('  disk/zip:   %s' % fp['uncompressed'])
        print('  live RAM:   %s (min recommended: %s)' % (fp['live_ram'], fp['recommended_min_ram']))
    return 0
