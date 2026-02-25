use clap::Parser;
use crc32fast::Hasher;
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};
use walkdir::WalkDir;

/// Command Line Interface definition using Clap
#[derive(Parser)]
#[command(name = "sfv_tool")]
#[command(version = "1.0")]
#[command(about = "Creates and verifies SFV (Simple File Verification) files.", long_about = None)]
struct Cli {
    /// Target directory to create SFV, or SFV file to verify
    #[arg(default_value = ".")]
    target: PathBuf,

    /// Custom output file name (only used when creating)
    #[arg(short, long, default_value = "sums.sfv")]
    output: String,

    /// Suppress "OK" messages during verification (only show failures/missing files)
    #[arg(short, long)]
    quiet: bool,
}

/// Calculates the CRC32 checksum of a file, returning an uppercase hex string.
fn calculate_crc32(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut hasher = Hasher::new();
    let mut buffer = [0; 8192];

    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }

    Ok(format!("{:08X}", hasher.finalize()))
}

/// Recursively computes CRC32 for files in target_dir and writes to the output file.
fn create_sfv(target_dir: &Path, output_name: &str) {
    let target_path = target_dir
        .canonicalize()
        .unwrap_or_else(|_| target_dir.to_path_buf());
    let sfv_file_path = target_path.join(output_name);

    println!("Scanning directory: {}", target_path.display());

    let mut files_to_process = Vec::new();
    for entry in WalkDir::new(&target_path) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();

        if path.is_file() && path != sfv_file_path {
            files_to_process.push(path.to_path_buf());
        }
    }

    let pb = ProgressBar::new(files_to_process.len() as u64);
    pb.set_style(
        ProgressStyle::default_bar()
            .template("{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {pos}/{len} files ({eta})")
            .unwrap()
            .progress_chars("#>-"),
    );

    let sfv_file = Mutex::new(File::create(&sfv_file_path).unwrap_or_else(|_| panic!("Could not create {}", output_name)));
    let files_processed = AtomicUsize::new(0);

    files_to_process.into_par_iter().for_each(|path| {
        let rel_path = path.strip_prefix(&target_path).unwrap();
        let rel_path_str = rel_path.to_string_lossy().replace("\\", "/");

        match calculate_crc32(&path) {
            Ok(crc) => {
                let mut file_lock = sfv_file.lock().unwrap();
                writeln!(file_lock, "{} {}", rel_path_str, crc).unwrap();
                drop(file_lock);
                
                files_processed.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => pb.println(format!("Error reading {}: {}", path.display(), e)),
        }

        pb.inc(1);
    });

    pb.finish_and_clear();
    println!(
        "Done! Processed {} files. Created: {}",
        files_processed.load(Ordering::Relaxed),
        sfv_file_path.display()
    );
}

/// Reads an SFV file and verifies the integrity of the files it lists.
fn verify_sfv(sfv_path: &Path, quiet: bool) {
    let sfv_path_resolved = sfv_path
        .canonicalize()
        .unwrap_or_else(|_| sfv_path.to_path_buf());
    let base_dir = sfv_path_resolved
        .parent()
        .unwrap_or_else(|| Path::new(""));

    println!("Verifying against: {}", sfv_path_resolved.display());

    let file = match File::open(&sfv_path_resolved) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("Error reading SFV file: {}", e);
            return;
        }
    };

    let reader = BufReader::new(file);

    let valid_lines: Vec<String> = reader
        .lines()
        .filter_map(Result::ok)
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
        .collect();

    let pb = ProgressBar::new(valid_lines.len() as u64);
    pb.set_style(
        ProgressStyle::default_bar()
            .template("{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {pos}/{len} files ({eta})")
            .unwrap()
            .progress_chars("#>-"),
    );

    let all_ok = AtomicBool::new(true);

    valid_lines.into_par_iter().for_each(|line| {
        let parts: Vec<&str> = line.rsplitn(2, ' ').collect();
        if parts.len() != 2 {
            pb.println(format!("Skipping invalid line format: {}", line));
            pb.inc(1);
            return;
        }

        let expected_crc = parts[0].to_uppercase();
        let file_name = parts[1];
        let target_file = base_dir.join(file_name);

        if !target_file.is_file() {
            pb.println(format!("[{}] -> MISSING", file_name));
            all_ok.store(false, Ordering::Relaxed);
        } else {
            match calculate_crc32(&target_file) {
                Ok(actual_crc) => {
                    if actual_crc == expected_crc {
                        if !quiet {
                            pb.println(format!("[{}] -> OK", file_name));
                        }
                    } else {
                        pb.println(format!(
                            "[{}] -> FAILED (Expected {}, got {})",
                            file_name, expected_crc, actual_crc
                        ));
                        all_ok.store(false, Ordering::Relaxed);
                    }
                }
                Err(_) => {
                    pb.println(format!("[{}] -> FAILED TO READ", file_name));
                    all_ok.store(false, Ordering::Relaxed);
                }
            }
        }

        pb.inc(1);
    });

    pb.finish_and_clear();
    println!("{}", "-".repeat(40));
    
    if all_ok.load(Ordering::Relaxed) {
        println!("Verification successful! All files match.");
    } else {
        println!("Verification failed! One or more files are missing or corrupted.");
    }
}

fn main() {
    // Let Clap parse the arguments
    let cli = Cli::parse();
    let target = cli.target.as_path();

    if target.is_dir() {
        create_sfv(target, &cli.output);
    } else if target.is_file() {
        verify_sfv(target, cli.quiet);
    } else {
        eprintln!(
            "Error: '{}' does not exist or is not accessible.",
            target.display()
        );
    }
}
