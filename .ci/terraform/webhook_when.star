# Pushes to branches of metor-io/metor. The GitHub hook subscribes to push events alone; this also
# skips anything else (a pull_request event, a ping, another repository using the same URL and
# secret, a deleted branch), so code from forks never runs.
headers['x-github-event'] == 'push' \
  and body.repository.full_name == 'metor-io/metor' \
  and not getattr(body, 'deleted', False) \
  and body.ref.startswith('refs/heads/')
