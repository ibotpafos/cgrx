# Agent pre-apply rules


## Quality finding review

Use `get_candidate_details` to review source evidence and impact. Check the
snapshot before editing and re-list stale findings. Review the diff, run the
repository's affected checks and inspect change gates where the project uses them.
Record the review decision with `update_quality_candidate_status`.
