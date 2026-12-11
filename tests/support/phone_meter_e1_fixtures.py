"""Only synthetic E1 fixtures; never load user readings."""
NOW = 1000000


def records():
    claude = {'observed_at': NOW - 50, 'written_at': NOW - 40,
              'rate_limits': {'five_hour': {'used_percentage': 0, 'resets_at': NOW + 500},
                              'seven_day': {'used_percentage': 12.5, 'resets_at': NOW + 5000}}}
    status = {'updated_at': NOW - 10, 'interval_s': 120, 'meters': {
        'claude': {'ok': True, 'stale': False, 'as_of': NOW - 50, 'checked_at': NOW - 20},
        'codex': {'ok': True, 'stale': False, 'as_of': NOW - 50, 'checked_at': NOW - 20,
                  'primary': {'window_min': 10080, 'pct': 75.25, 'resets_at_epoch': NOW + 5000},
                  'secondary': {'window_min': 300, 'pct': 25, 'resets_at_epoch': NOW + 500}}}}
    return claude, status
