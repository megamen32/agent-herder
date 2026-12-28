use super::*;

#[derive(Debug, Clone)]
pub struct BlockRepository {
    path: PathBuf,
}

impl BlockRepository {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        Ok(Self { path })
    }

    pub fn save(&self, block: BlockDefinition) -> io::Result<BlockDefinition> {
        if block.name.is_empty()
            || block.name.len() > 128
            || block.source.is_empty()
            || block.signature.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid block definition",
            ));
        }
        let declaration = block_declaration(&block.signature).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid block signature")
        })?;
        validate_fragment(&declaration, &block.source)?;
        let mut blocks = self.read()?;
        if let Some(existing) = blocks.iter_mut().find(|item| item.name == block.name) {
            *existing = block.clone();
        } else {
            blocks.push(block.clone());
        }
        blocks.sort_by(|left, right| left.name.cmp(&right.name));
        self.write(&blocks)?;
        Ok(block)
    }

    pub fn list(&self) -> io::Result<Vec<BlockDefinition>> {
        let mut blocks = self.read()?;
        for builtin in [github_wait_ci(), resource_wait(), bezbrowser_wait_inbox()] {
            if !blocks.iter().any(|block| block.name == builtin.name) {
                blocks.push(builtin);
            }
        }
        blocks.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(blocks)
    }

    pub fn get(&self, name: &str) -> io::Result<Option<BlockDefinition>> {
        Ok(self.list()?.into_iter().find(|block| block.name == name))
    }

    fn read(&self) -> io::Result<Vec<BlockDefinition>> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    fn write(&self, blocks: &[BlockDefinition]) -> io::Result<()> {
        let temporary = self.path.with_extension("tmp");
        let mut output = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
        crate::json_file::to_writer(&mut output, blocks)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        std::io::Write::flush(&mut output)?;
        output.sync_all()?;
        fs::rename(temporary, &self.path)
    }
}

