# Arguments passed to github.star's main(...) from the GitHub push payload.
{'repository': body.repository.full_name, 'ref': body.ref, 'sha': body.after}
