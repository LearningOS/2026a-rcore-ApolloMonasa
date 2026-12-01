use clap::{App, Arg};
use easy_fs::{BlockDevice, EasyFileSystem};
use std::fs::{read_dir, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::Mutex;

const BLOCK_SZ: usize = 512;

struct BlockFile(Mutex<File>);

impl BlockDevice for BlockFile {
    fn read_block(&self, block_id: usize, buf: &mut [u8]) {
        let mut file = self.0.lock().unwrap();
        file.seek(SeekFrom::Start((block_id * BLOCK_SZ) as u64))
            .expect("Error when seeking!");
        assert_eq!(file.read(buf).unwrap(), BLOCK_SZ, "Not a complete block!");
    }

    fn write_block(&self, block_id: usize, buf: &[u8]) {
        let mut file = self.0.lock().unwrap();
        file.seek(SeekFrom::Start((block_id * BLOCK_SZ) as u64))
            .expect("Error when seeking!");
        assert_eq!(file.write(buf).unwrap(), BLOCK_SZ, "Not a complete block!");
    }
}

fn main() {
    easy_fs_pack().expect("Error when packing easy-fs!");
}

fn easy_fs_pack() -> std::io::Result<()> {
    let matches = App::new("EasyFileSystem packer")
        .arg(
            Arg::with_name("source")
                .short("s")
                .long("source")
                .takes_value(true)
                .help("Executable source dir(with backslash)"),
        )
        .arg(
            Arg::with_name("target")
                .short("t")
                .long("target")
                .takes_value(true)
                .help("Executable target dir(with backslash)"),
        )
        .get_matches();
    let src_path = matches.value_of("source").unwrap();
    let target_path = matches.value_of("target").unwrap();
    println!("src_path = {}\ntarget_path = {}", src_path, target_path);
    let block_file = Arc::new(BlockFile(Mutex::new({
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(format!("{}{}", target_path, "fs.img"))?;
        f.set_len(16 * 2048 * 512).unwrap();
        f
    })));
    // 16MiB, at most 4095 files
    let efs = EasyFileSystem::create(block_file, 16 * 2048, 1);
    let root_inode = Arc::new(EasyFileSystem::root_inode(&efs));
    let apps: Vec<_> = read_dir(src_path)
        .unwrap()
        .into_iter()
        .map(|dir_entry| {
            let mut name_with_ext = dir_entry.unwrap().file_name().into_string().unwrap();
            name_with_ext.drain(name_with_ext.find('.').unwrap()..name_with_ext.len());
            name_with_ext
        })
        .collect();
    for app in apps {
        // load app data from host file system
        let mut host_file = File::open(format!("{}{}", target_path, app)).unwrap();
        let mut all_data: Vec<u8> = Vec::new();
        host_file.read_to_end(&mut all_data).unwrap();
        // create a file in easy-fs
        let inode = root_inode.create(app.as_str()).unwrap();
        // write data to easy-fs
        inode.write_at(0, all_data.as_slice());
    }
    // list apps
    // for app in root_inode.ls() {
    //     println!("{}", app);
    // }
    Ok(())
}

#[test]
fn efs_test() -> std::io::Result<()> {
    let block_file = Arc::new(BlockFile(Mutex::new({
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open("target/fs.img")?;
        f.set_len(8192 * 512).unwrap();
        f
    })));
    EasyFileSystem::create(block_file.clone(), 4096, 1);
    let efs = EasyFileSystem::open(block_file.clone());
    let root_inode = EasyFileSystem::root_inode(&efs);
    root_inode.create("filea");
    root_inode.create("fileb");
    for name in root_inode.ls() {
        println!("{}", name);
    }
    let filea = root_inode.find("filea").unwrap();
    let greet_str = "Hello, world!";
    filea.write_at(0, greet_str.as_bytes());
    //let mut buffer = [0u8; 512];
    let mut buffer = [0u8; 233];
    let len = filea.read_at(0, &mut buffer);
    assert_eq!(greet_str, core::str::from_utf8(&buffer[..len]).unwrap(),);

    let mut random_str_test = |len: usize| {
        filea.clear();
        assert_eq!(filea.read_at(0, &mut buffer), 0,);
        let mut str = String::new();
        use rand;
        // random digit
        for _ in 0..len {
            str.push(char::from('0' as u8 + rand::random::<u8>() % 10));
        }
        filea.write_at(0, str.as_bytes());
        let mut read_buffer = [0u8; 127];
        let mut offset = 0usize;
        let mut read_str = String::new();
        loop {
            let len = filea.read_at(offset, &mut read_buffer);
            if len == 0 {
                break;
            }
            offset += len;
            read_str.push_str(core::str::from_utf8(&read_buffer[..len]).unwrap());
        }
        assert_eq!(str, read_str);
    };

    random_str_test(4 * BLOCK_SZ);
    random_str_test(8 * BLOCK_SZ + BLOCK_SZ / 2);
    random_str_test(100 * BLOCK_SZ);
    random_str_test(70 * BLOCK_SZ + BLOCK_SZ / 7);
    random_str_test((12 + 128) * BLOCK_SZ);
    random_str_test(400 * BLOCK_SZ);
    random_str_test(1000 * BLOCK_SZ);
    random_str_test(2000 * BLOCK_SZ);

    Ok(())
}

/// 硬链接 / unlink / inode 回收 的用户态测试（与 efs_test 用不同的镜像文件，避免并行冲突）
#[test]
fn link_unlink_test() -> std::io::Result<()> {
    let block_file = Arc::new(BlockFile(Mutex::new({
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open("target/fs_link.img")?;
        f.set_len(4096 * 512).unwrap();
        f
    })));
    EasyFileSystem::create(block_file.clone(), 4096, 1);
    let efs = EasyFileSystem::open(block_file.clone());
    let root_inode = Arc::new(EasyFileSystem::root_inode(&efs));

    // 读出整个文件内容的辅助闭包
    let read_all = |inode: &Arc<easy_fs::Inode>| -> String {
        let mut buf = [0u8; 97];
        let mut out = String::new();
        let mut offset = 0;
        loop {
            let len = inode.read_at(offset, &mut buf);
            if len == 0 {
                break;
            }
            offset += len;
            out.push_str(core::str::from_utf8(&buf[..len]).unwrap());
        }
        out
    };

    // ---- 基本硬链接：两个名字指向同一个 inode，nlink 同步 ----
    let filea = root_inode.create("filea").unwrap();
    let content: String = (0..3000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    filea.write_at(0, content.as_bytes());
    let linka = root_inode.find("filea").unwrap();
    assert!(root_inode.link("linka", &linka));
    assert_eq!(filea.get_inode_id(), root_inode.find("linka").unwrap().get_inode_id());
    assert_eq!(filea.nlink(), 2);
    assert_eq!(read_all(&root_inode.find("linka").unwrap()), content);
    // 名字已存在 / 超长 / 为空 都应失败
    assert!(!root_inode.link("linka", &linka));
    assert!(!root_inode.link("a-very-very-very-long-name!!", &linka));
    assert!(!root_inode.link("", &linka));
    assert_eq!(filea.nlink(), 2);

    // ---- unlink：nlink 减一，目录项消失，数据仍可通过另一个名字访问 ----
    let (inode, nlink) = root_inode.unlink("filea").unwrap();
    assert_eq!(inode.get_inode_id(), filea.get_inode_id());
    assert_eq!(nlink, 1);
    assert!(root_inode.find("filea").is_none());
    assert!(root_inode.unlink("filea").is_none());
    assert_eq!(read_all(&root_inode.find("linka").unwrap()), content);

    // ---- 最后一个链接被删掉：free 回收数据块与 inode，之后名字彻底消失 ----
    let (inode, nlink) = root_inode.unlink("linka").unwrap();
    assert_eq!(nlink, 0);
    inode.free();
    assert!(root_inode.find("linka").is_none());
    assert!(root_inode.ls().is_empty());

    // ---- 墓碑槽位复用：删掉中间的文件再新建，新目录项应落在空出来的槽位上，
    //      且 ls 不会把空槽位列出来 ----
    // 此时位图里 1 号 inode 是空闲的（filea/linka 已回收），f0..f3 依次拿到 1、2、3、4
    for name in ["f0", "f1", "f2", "f3"] {
        root_inode.create(name).unwrap();
    }
    assert_eq!(root_inode.ls(), vec!["f0", "f1", "f2", "f3"]);
    let (gone, nlink) = root_inode.unlink("f1").unwrap();
    assert_eq!(nlink, 0);
    assert_eq!(gone.get_inode_id(), 2);
    gone.free();
    assert_eq!(root_inode.ls(), vec!["f0", "f2", "f3"]);
    // 位图按最低空闲位分配：新文件复用刚回收的 2 号 inode，目录项落在 f1 空出的第 2 个槽位
    let reused = root_inode.create("new").unwrap();
    assert_eq!(reused.get_inode_id(), 2);
    assert_eq!(reused.nlink(), 1);
    assert_eq!(read_all(&reused), "");
    assert_eq!(root_inode.ls(), vec!["f0", "new", "f2", "f3"]);
    reused.write_at(0, b"fresh");
    assert_eq!(read_all(&reused), "fresh");

    // ---- 再新建一个文件：目录项追加到末尾，编号继续递增 ----
    let again = root_inode.create("f1").unwrap();
    assert_eq!(again.get_inode_id(), 5);
    assert_eq!(root_inode.ls(), vec!["f0", "new", "f2", "f3", "f1"]);

    Ok(())
}
