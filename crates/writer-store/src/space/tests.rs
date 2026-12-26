use super::*;

#[test]
fn required_space_is_summed_only_on_the_same_volume() {
    let areas = [
        (Area::Temp, Path::new("temp"), 100),
        (Area::Vault, Path::new("vault"), 110),
        (Area::Output, Path::new("output"), 90),
    ];
    let combined = check_volumes(&areas, |_| Ok((0, MARGIN + 299)))
        .unwrap_err()
        .to_string();
    for name in ["临时文件", "文库", "目标目录"] {
        assert!(combined.contains(name));
    }
    check_volumes(&areas, |_| Ok((0, MARGIN + 300))).unwrap();
    check_volumes(&areas, |path| {
        Ok((u64::from(path == Path::new("vault")), MARGIN + 190))
    })
    .unwrap();
    for (area, path, bytes) in areas {
        let failure = check_volumes(&areas, |p| {
            if p == path {
                Ok((1, MARGIN + bytes - 1))
            } else {
                Ok((2, u64::MAX))
            }
        });
        assert!(failure.unwrap_err().to_string().contains(area.name()));
    }
}
