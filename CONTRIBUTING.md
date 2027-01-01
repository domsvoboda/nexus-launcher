# Contributing to Nexus Launcher

## Help translate Nexus

[**Open Nexus Launcher in Tolgee**](https://app.tolgee.io/projects/36162)

Sign in, choose your language, and suggest a translation. You do not need a
GitHub fork or a local build. Leave unfinished items empty: the launcher uses
English when a translation or the requested plural form is missing. To add a
language or report missing context, open a GitHub issue with the screen, action
and language. Remove personal data from screenshots.

* Keep named parameters intact. `{count}` in Tolgee is `{{count}}` in the
  launcher's flat JSON files. Translate each plural category in context.
* Keep commands, links, literal switches and markup unchanged. Don't translate
  game titles, gamertags or chat messages.
* Suggest improvements against the existing entry. Don't create a second key
  just because a label appears in another panel.

Tolgee is the source for community translations. Maintainers review suggestions
there and sync accepted translations in one pull request to `develop`. Please
avoid opening translation-only pull requests. If you already submitted work on
GitHub, link it so we can preserve credit and check for more recent translations.
We don't automatically close or merge those pull requests.

## Changing the launcher

Target `develop`. Search `locales/en.json` first, including Social and Overlay.
Reuse a key when its meaning, parameters and grammar fit. Otherwise add English
in the same PR as the UI change. Use `Lang::t`, `t_values` or `t_count` and pass
translated values into Slint. For launcher messages arriving over IPC, match
the exact English source through `Lang::text`; don't run user content through
message matching. Keep the loader, settings and language mappings in sync.

Run the offline checks without a Tolgee account:

```sh
python3 -IB -m unittest discover -s scripts -p 'test_tolgee_*.py'
python3 -IB scripts/tolgee_sync.py check "$(git rev-parse HEAD)"
```

The checks cover the catalogue structure, argument contracts, literal lookups,
game language names and common UI mistakes. They cannot infer the semantics of
dynamic strings. Check the affected screen in a translated locale and with a
missing translation, including notifications and accessibility labels.

## Maintainer sync

The **Sync Nexus translations** workflow runs trusted `main` tools and reads
only catalogue blobs from `develop`. Use **plan** before writes. For a detailed
review, use trusted tools with a private copy of the exact catalogue blobs:

```sh
umask 077
work=$(mktemp -d)
base=$(python3 -IB scripts/tolgee_pr.py prepare "$work/locales")
python3 -IB scripts/tolgee_sync.py plan "$base" --locales "$work/locales" --details "$work/review.json"
```

Never commit the review file or upload it as a CI artifact. The public status
export includes current texts, review states, outdated flags and active
suggestions separately. The inventory includes unshipped languages; `fi-FI`
maps to `fi`, `zh-Hans` to `zh-CN`, and `zh-Hant` stays distinct. Five historical
key names are mapped without creating new entries or discarding their history.

1. Review the missing English keys and similar groups for context, punctuation,
   casing, parameters and plural variants. Only after approving **all** additions,
   dispatch **source** with the `source` digest. This creates missing English
   keys only. It never updates an existing key, accepts suggestions or deletes
   data. Resolve source drift in place with a separate review. Re-plan after
   any change, timeout or partial result; never retry a write blindly.
2. Resolve local-only translations, stale sources and conflicts before enabling
   automation. Preserve pending, reviewed and more recent work. Check attribution
   and import history. A proposal is not an accepted translation. Never clear a
   translation just because an export lacks it. Archive metadata and suggestion
   history and verify all consumers before separately retiring any entry.
3. **Export** without a digest proposes only missing target values from current,
   technically valid `TRANSLATED` and `REVIEWED` cells. To include replacements,
   first review **all** replacements and supply the distinct `export` digest.
   Review the single `automation/tolgee-develop` PR and its CI. Merge only into
   `develop`. If the job reports an unexpected branch or a stale proposal,
   inspect the previous PR and its first-parent delta before proceeding. Don't
   force-push, edit the branch manually or merge an obsolete proposal.
4. Before each release review active proposals and conflicts against the exact
   planned inputs. Obtain explicit approval for that release before accepting
   proposals. Re-fetch after any change and integrate through `develop`. For the
   final `main` commit, run `plan` with that exact revision and its own catalogues,
   not the current `develop` blobs. Supply the `release` digest and exact commit
   to **Native Launcher CI**. A changed snapshot invalidates review. A stale
   shipped translation blocks the build even if the text matches. Resolve it in
   Tolgee and plan again. Approval to translate is not approval to publish.

### Activation and credentials

Leave the repository variable `TOLGEE_SYNC_ENABLED` unset until reconciliation
and setup are complete. **Plan** uses public reads, no environment and no token.
Protect `main` and review workflow and script changes. Configure both GitHub
environments below to allow deployments only from the **branch** `main`, not
tags, other branches or PR refs. Do not rely on a workflow condition as a secret
boundary. Remove repository and inherited organization write secrets for this
integration; rotate any previously exposed credentials. Verify the restrictions
before provisioning the following secrets, each only in its own environment:

* `tolgee-source`: require independent reviewer approval, disallow self-review
  and administrator bypass. Check the exact source digest before approving.
  Give `TOLGEE_SOURCE_API_KEY` only the project permissions required to create
  the reviewed English keys. Never put this key in the scheduled environment.
* `tolgee-export`: for scheduled or manually requested PRs. Give the repository
  owner's fine-grained `TOLGEE_PR_TOKEN` access to this repository only, Contents
  and Pull requests write, so ordinary PR checks run. No Tolgee key is needed.

Set `TOLGEE_SYNC_ENABLED` to `true` to enable manual writes, daily additions and
the metadata-only contributor comment. Unset it to stop new writes and cancel
already queued or running write jobs separately. Guidance uses only the job's
short-lived GitHub token. No sync job runs fork code or consumes PR artifacts.
