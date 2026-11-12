"""Build a server instance folder from a base install with NTFS hard links (spike S3, docs/05-spikes.md).

Every file of <base> gets a hard link at the same relative path under <instance>; directories are created.
No file content is copied or changed. Both folders must be on the same NTFS volume. Refuses to touch an
existing <instance>. Prints how many files were linked.

  make_instance.py <base> <instance>
  make_instance.py --check <base> <instance>   compare: which instance files are no longer links of the base
                                               (replaced by a writer) and which are new

Removing an instance: delete its folder; the base keeps its files (hard links are separate names).
"""
import os
import sys


def files(root):
    for directory, _, names in os.walk(root):
        for name in names:
            path = os.path.join(directory, name)
            yield os.path.relpath(path, root)


def build(base, instance):
    if os.path.exists(instance):
        sys.exit(f"{instance} already exists")
    count = 0
    for rel in files(base):
        target = os.path.join(instance, rel)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        os.link(os.path.join(base, rel), target)
        count += 1
    print(f"linked {count} files from {base} into {instance}")


def check(base, instance):
    base_files = set(files(base))
    replaced, new = [], []
    for rel in files(instance):
        if rel not in base_files:
            new.append(rel)
        elif not os.path.samefile(os.path.join(base, rel), os.path.join(instance, rel)):
            replaced.append(rel)
    missing = sorted(base_files - set(files(instance)))
    print(f"replaced (no longer the base's file): {replaced or 'none'}")
    print(f"new in the instance: {new or 'none'}")
    print(f"missing from the instance: {missing or 'none'}")


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--check":
        check(sys.argv[2], sys.argv[3])
    elif len(sys.argv) == 3:
        build(sys.argv[1], sys.argv[2])
    else:
        sys.exit(__doc__)
